//! NewUi 3 robot face: rendering via [`openpilot_ui_framework::draw::Draw`]
//! (`mici/onroad/robot_face.py`).
//!
//! Display only: draws the glowing superellipse eyes, steering wheel, worn
//! props, particles and set-speed odometer inside the onroad viewport.

use super::model::{
    clamp, ease_in_out_sine, ease_out_back, eye_span_arrays, fract, vnoise, EyeShape, EyeSpans,
    FaceModel, Particle, ParticleKind, SpringId,
};
use crate::paint as ui_paint;
use openpilot_startup_ui::overlay_cache::Backend;
use openpilot_ui_framework::{
    draw::{Draw, ImageDraw, Ring, TextDraw},
    geometry::{Point, Rect},
    text::Font,
    text_layout::float,
    Error,
};
use std::f64::consts::PI;

pub type Rgb = (f64, f64, f64);

pub const GAP: f64 = 110.0;
pub const EYE_Y: f64 = -6.0;
pub const EYE_SCALE: (f64, f64) = (0.92, 0.94);
pub const SUPER_N: f64 = 3.2;
pub const BANDS: usize = 12;
pub const GLOW_PX: f64 = 28.0;
pub const GLOW_LAYERS: usize = 7;
pub const GLOW_ALPHA: f64 = 0.064;
const GLOW_EDGE_FACTORS: [f64; 7] = [1.0, 0.92, 0.8, 0.65, 0.5, 0.33, 0.16];

pub const EYE_TOP: Rgb = (255.0, 226.0, 188.0);
pub const GLOW: Rgb = (255.0, 136.0, 48.0);
pub const GREEN_EYE: Rgb = (172.0, 255.0, 208.0);
pub const GREEN_GLOW: Rgb = (30.0, 224.0, 132.0);
pub const AMBER_EYE: Rgb = (255.0, 210.0, 120.0);
pub const AMBER_GLOW: Rgb = (255.0, 150.0, 0.0);
pub const RED_EYE: Rgb = (255.0, 160.0, 150.0);
pub const RED_GLOW: Rgb = (255.0, 46.0, 40.0);
pub const BOTTOM_MIX: f64 = 0.5;

pub const OK_GREEN: Rgb = (90.0, 235.0, 150.0);
pub const AMBER: Rgb = (255.0, 176.0, 40.0);

pub const WHEEL_R: f64 = 96.0;
pub const WHEEL_RIM: f64 = 8.0;
pub const WHEEL_DROP: f64 = 52.0;
pub const WHEEL_HIDE: f64 = 74.0;
pub const WHEEL_GAP: f64 = 6.0;
pub const HAND_AT: f64 = 38.0;
pub const HAND_R: f64 = 13.0;
pub const WHEEL_TURN_GAIN: f64 = 3.0;
pub const GRIP_GROW: f64 = 0.22;

pub const SPEED_FONT: f64 = 120.0;
pub const SPEED_ROLL_S: f64 = 0.4;
pub const SPEED_SHUT_S: f64 = 0.18;
pub const SPEED_OUT_S: f64 = 0.3;
pub const DIGIT_DROP: f64 = 0.077;
pub const DIGIT_HALF: f64 = 0.39;

/// Use the high-resolution Latin SemiBold atlas so 120 px speed digits, `?`
/// and `Z` stay sharp regardless of UI locale (same convention as `ClockFace`).
pub const FONT: Font = Font::SemiBoldRaw;

pub const GLOW_TEX_SIZE: i32 = 128;

pub fn wheel_turn_max() -> f64 {
    ((WHEEL_DROP + HAND_R) / WHEEL_R).acos().to_degrees() - HAND_AT
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

pub fn rgba(c: Rgb, a: f64) -> u32 {
    ui_paint::color(
        clamp(c.0, 0.0, 255.0) as u8,
        clamp(c.1, 0.0, 255.0) as u8,
        clamp(c.2, 0.0, 255.0) as u8,
        (clamp(a, 0.0, 1.0) * 255.0) as u8,
    )
}

/// Generate a 128×128 white radial gradient RGBA buffer (`density = 0.0`)
/// matching `rl.gen_image_gradient_radial(128, 128, 0.0, WHITE, transparent)`.
pub fn glow_rgba_128() -> Vec<u8> {
    let size = GLOW_TEX_SIZE as usize;
    let center = (size as f64) * 0.5;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let dist = ((x as f64 - center).hypot(y as f64 - center) / center).clamp(0.0, 1.0);
            let alpha = ((1.0 - dist) * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct FaceTransform {
    tx: f64,
    ty: f64,
    rot_deg: f64,
    cos_r: f64,
    sin_r: f64,
    sx: f64,
    sy: f64,
}

impl FaceTransform {
    fn pt(&self, x: f64, y: f64) -> Point {
        let px = x * self.sx;
        let py = y * self.sy;
        Point {
            x: float(self.tx + self.cos_r * px - self.sin_r * py),
            y: float(self.ty + self.sin_r * px + self.cos_r * py),
        }
    }

    fn avg_scale(&self) -> f64 {
        (self.sx.abs() + self.sy.abs()) * 0.5
    }
}

fn pt(x: f64, y: f64) -> Point {
    Point {
        x: float(x),
        y: float(y),
    }
}

fn quad_curve(x0: f64, y0: f64, cx: f64, cy: f64, x1: f64, y1: f64, n: usize) -> Vec<(f64, f64)> {
    (0..=n)
        .map(|i| {
            let t = (i as f64) / (n as f64);
            let om = 1.0 - t;
            (
                om * om * x0 + 2.0 * om * t * cx + t * t * x1,
                om * om * y0 + 2.0 * om * t * cy + t * t * y1,
            )
        })
        .collect()
}

fn rounded_rect_points(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    roundness: f64,
    segments: usize,
) -> Vec<(f64, f64)> {
    let r = (clamp(roundness, 0.0, 1.0) * w.min(h) * 0.5).max(0.0);
    if r <= 1e-4 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    let segs = segments.max(1);
    let corners = [
        (x + w - r, y + r, -PI * 0.5, 0.0),
        (x + w - r, y + h - r, 0.0, PI * 0.5),
        (x + r, y + h - r, PI * 0.5, PI),
        (x + r, y + r, PI, PI * 1.5),
    ];
    let mut pts = Vec::with_capacity(4 * (segs + 1));
    for (cx, cy, a0, a1) in corners {
        for i in 0..=segs {
            let a = a0 + (a1 - a0) * (i as f64) / (segs as f64);
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    pts
}

/// Draw a star-shaped polygon as a single CCW triangle strip from its centroid.
fn draw_poly_screen(pts: &[Point], col: u32, draw: &mut dyn Draw) -> Result<(), Error> {
    if pts.len() < 3 {
        return Ok(());
    }
    let mut area = 0.0f64;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area += f64::from(a.x) * f64::from(b.y) - f64::from(b.x) * f64::from(a.y);
    }
    let ordered: Vec<Point> = if area > 0.0 {
        pts.iter().rev().copied().collect()
    } else {
        pts.to_vec()
    };
    let inv = 1.0 / (ordered.len() as f64);
    let cx: f64 = ordered.iter().map(|p| f64::from(p.x)).sum::<f64>() * inv;
    let cy: f64 = ordered.iter().map(|p| f64::from(p.y)).sum::<f64>() * inv;
    let center = pt(cx, cy);

    // Strip `[p0, p1, c, p2, c, p3, ..., p_{n-1}, c, p0]` produces every fan
    // triangle `(p_i, p_{i+1}, c)` with uniform CCW winding.
    let mut strip = Vec::with_capacity(ordered.len() * 2 + 1);
    strip.push(ordered[0]);
    strip.push(ordered[1]);
    strip.push(center);
    for &p in &ordered[2..] {
        strip.push(p);
        strip.push(center);
    }
    strip.push(ordered[0]);
    draw.triangle_strip(&strip, col)
}

fn draw_poly_face(
    tf: &FaceTransform,
    pts: &[(f64, f64)],
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if pts.len() < 3 || a <= 0.001 {
        return Ok(());
    }
    let screen: Vec<Point> = pts.iter().map(|&(x, y)| tf.pt(x, y)).collect();
    draw_poly_screen(&screen, rgba(c, a), draw)
}

fn draw_ellipse_face(
    tf: &FaceTransform,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if rx <= 0.0 || ry <= 0.0 {
        return Ok(());
    }
    const SEGMENTS: usize = 24;
    let pts: Vec<Point> = (0..SEGMENTS)
        .map(|i| {
            let a = (i as f64) / (SEGMENTS as f64) * 2.0 * PI;
            tf.pt(cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect();
    draw_poly_screen(&pts, col, draw)
}

#[allow(clippy::too_many_arguments)]
fn draw_sector_face(
    tf: &FaceTransform,
    cx: f64,
    cy: f64,
    r: f64,
    start_deg: f64,
    end_deg: f64,
    segments: usize,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if r <= 0.0 || segments == 0 {
        return Ok(());
    }
    let center = tf.pt(cx, cy);
    let mut arc = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let deg = start_deg + (end_deg - start_deg) * (i as f64) / (segments as f64);
        let rad = deg.to_radians();
        arc.push(tf.pt(cx + r * rad.cos(), cy + r * rad.sin()));
    }
    let mut strip = Vec::with_capacity(arc.len() * 2);
    strip.push(arc[0]);
    strip.push(arc[1]);
    strip.push(center);
    for &p in &arc[2..] {
        strip.push(p);
        strip.push(center);
    }
    draw.triangle_strip(&strip, col)
}

#[allow(clippy::too_many_arguments)]
fn draw_sector_screen(
    cx: f64,
    cy: f64,
    r: f64,
    start_deg: f64,
    end_deg: f64,
    segments: usize,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if r <= 0.0 || segments == 0 {
        return Ok(());
    }
    let center = pt(cx, cy);
    let mut arc = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let deg = start_deg + (end_deg - start_deg) * (i as f64) / (segments as f64);
        let rad = deg.to_radians();
        arc.push(pt(cx + r * rad.cos(), cy + r * rad.sin()));
    }
    let mut strip = Vec::with_capacity(arc.len() * 2);
    strip.push(arc[0]);
    strip.push(arc[1]);
    strip.push(center);
    for &p in &arc[2..] {
        strip.push(p);
        strip.push(center);
    }
    draw.triangle_strip(&strip, col)
}

fn draw_stroke_face(
    tf: &FaceTransform,
    pts: &[(f64, f64)],
    thick: f64,
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if pts.is_empty() || a <= 0.001 {
        return Ok(());
    }
    let col = rgba(c, a);
    let scaled_thick = float(thick * tf.avg_scale());
    let scaled_radius = float(thick * 0.5 * tf.avg_scale());
    let screen: Vec<Point> = pts.iter().map(|&(x, y)| tf.pt(x, y)).collect();
    for pair in screen.windows(2) {
        draw.line(pair[0], pair[1], scaled_thick, col)?;
    }
    for &p in &screen {
        draw.circle(p, scaled_radius, col)?;
    }
    Ok(())
}

fn draw_ribbon_face(
    tf: &FaceTransform,
    pts: &[(f64, f64)],
    thick: f64,
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if pts.len() < 2 || a <= 0.005 {
        return Ok(());
    }
    let half = thick * 0.5;
    let mut strip = Vec::with_capacity(pts.len() * 2);
    for (i, &(x, y)) in pts.iter().enumerate() {
        let (x0, y0) = pts[i.saturating_sub(1)];
        let (x1, y1) = pts[(i + 1).min(pts.len() - 1)];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let n = dx.hypot(dy);
        let n = if n == 0.0 { 1.0 } else { n };
        let nx = -dy / n * half;
        let ny = dx / n * half;
        strip.push(tf.pt(x + nx, y + ny));
        strip.push(tf.pt(x - nx, y - ny));
    }
    let col = rgba(c, a);
    draw.triangle_strip(&strip, col)?;
    for ((x, y), (px, py)) in [(pts[0], pts[1]), (pts[pts.len() - 1], pts[pts.len() - 2])] {
        let out = (y - py).atan2(x - px).to_degrees();
        draw_sector_face(tf, x, y, half, out - 90.0, out + 90.0, 10, col, draw)?;
    }
    Ok(())
}

fn draw_ribbon_screen(
    pts: &[(f64, f64)],
    thick: f64,
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if pts.len() < 2 || a <= 0.005 {
        return Ok(());
    }
    let half = thick * 0.5;
    let mut strip = Vec::with_capacity(pts.len() * 2);
    for (i, &(x, y)) in pts.iter().enumerate() {
        let (x0, y0) = pts[i.saturating_sub(1)];
        let (x1, y1) = pts[(i + 1).min(pts.len() - 1)];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let n = dx.hypot(dy);
        let n = if n == 0.0 { 1.0 } else { n };
        let nx = -dy / n * half;
        let ny = dx / n * half;
        strip.push(pt(x + nx, y + ny));
        strip.push(pt(x - nx, y - ny));
    }
    let col = rgba(c, a);
    draw.triangle_strip(&strip, col)?;
    for ((x, y), (px, py)) in [(pts[0], pts[1]), (pts[pts.len() - 1], pts[pts.len() - 2])] {
        let out = (y - py).atan2(x - px).to_degrees();
        draw_sector_screen(x, y, half, out - 90.0, out + 90.0, 10, col, draw)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect_face(
    tf: &FaceTransform,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    roundness: f64,
    segments: usize,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let pts = rounded_rect_points(x, y, w, h, roundness, segments);
    let screen: Vec<Point> = pts.iter().map(|&(px, py)| tf.pt(px, py)).collect();
    draw_poly_screen(&screen, col, draw)
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect_lines_face(
    tf: &FaceTransform,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    roundness: f64,
    segments: usize,
    thick: f64,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let pts = rounded_rect_points(x, y, w, h, roundness, segments);
    let n = pts.len();
    if n < 3 {
        return Ok(());
    }
    let half = thick * 0.5;
    let mut strip = Vec::with_capacity((n + 1) * 2);
    for i in 0..=n {
        let idx = i % n;
        let prev = pts[(idx + n - 1) % n];
        let curr = pts[idx];
        let next = pts[(idx + 1) % n];
        let dx = next.0 - prev.0;
        let dy = next.1 - prev.1;
        let len = dx.hypot(dy);
        let len = if len == 0.0 { 1.0 } else { len };
        let nx = -dy / len * half;
        let ny = dx / len * half;
        strip.push(tf.pt(curr.0 + nx, curr.1 + ny));
        strip.push(tf.pt(curr.0 - nx, curr.1 - ny));
    }
    draw.triangle_strip(&strip, col)
}

#[allow(clippy::too_many_arguments)]
fn draw_blob_face(
    tf: &FaceTransform,
    glow_id: Option<u32>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let Some(id) = glow_id else {
        return Ok(());
    };
    if a <= 0.001 {
        return Ok(());
    }
    let center = tf.pt(x, y);
    let dw = float(w * tf.sx.abs());
    let dh = float(h * tf.sy.abs());
    draw.image(ImageDraw {
        id,
        source: Rect {
            x: 0.0,
            y: 0.0,
            width: GLOW_TEX_SIZE as f32,
            height: GLOW_TEX_SIZE as f32,
        },
        destination: Rect {
            x: center.x,
            y: center.y,
            width: dw,
            height: dh,
        },
        origin: Point {
            x: dw * 0.5,
            y: dh * 0.5,
        },
        rotation: float(tf.rot_deg),
        tint: rgba(c, a),
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_blob_screen(
    glow_id: Option<u32>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    c: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let Some(id) = glow_id else {
        return Ok(());
    };
    if a <= 0.001 {
        return Ok(());
    }
    draw.image(ImageDraw {
        id,
        source: Rect {
            x: 0.0,
            y: 0.0,
            width: GLOW_TEX_SIZE as f32,
            height: GLOW_TEX_SIZE as f32,
        },
        destination: Rect {
            x: float(x - w * 0.5),
            y: float(y - h * 0.5),
            width: float(w),
            height: float(h),
        },
        origin: Point::default(),
        rotation: 0.0,
        tint: rgba(c, a),
    })
}

struct EyeGeo {
    spans: EyeSpans,
    bottom_max: f64,
}

fn eye_geometry(
    model: &FaceModel,
    side: i32,
    ex: f64,
    ey: f64,
    w: f64,
    h: f64,
    up: f64,
    low: f64,
    tilt: f64,
) -> Option<EyeGeo> {
    let spans = eye_span_arrays(
        ex,
        ey,
        w,
        h,
        SUPER_N,
        up,
        low,
        tilt,
        model.spring(SpringId::Smile).v,
        model.spring(SpringId::Sag).v,
        side,
        36,
    );
    let mut bottom_max = f64::NEG_INFINITY;
    let mut any = false;
    for (i, &vis) in spans.visible.iter().enumerate() {
        if vis {
            any = true;
            if spans.bottom[i] > bottom_max {
                bottom_max = spans.bottom[i];
            }
        }
    }
    any.then_some(EyeGeo { spans, bottom_max })
}

fn visible_runs(visible: &[bool]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &v) in visible.iter().enumerate() {
        match (start, v) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                if i - s >= 2 {
                    runs.push((s, i - 1));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if visible.len() - s >= 2 {
            runs.push((s, visible.len() - 1));
        }
    }
    runs
}

fn interp_clamped(xq: f64, xs: &[f64], ys: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    if xq <= xs[0] {
        return ys[0];
    }
    let last = xs.len() - 1;
    if xq >= xs[last] {
        return ys[last];
    }
    let pos = xs.partition_point(|&v| v < xq);
    let i1 = pos.min(last);
    let i0 = i1.saturating_sub(1);
    let dx = xs[i1] - xs[i0];
    if dx.abs() <= 1e-12 {
        ys[i0]
    } else {
        let t = (xq - xs[i0]) / dx;
        ys[i0] + (ys[i1] - ys[i0]) * t
    }
}

fn draw_eye_glow(
    tf: &FaceTransform,
    geo: &EyeGeo,
    glow_c: Rgb,
    glow_a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let col = rgba(glow_c, glow_a * GLOW_ALPHA);
    let runs = visible_runs(&geo.spans.visible);
    for (r0, r1) in runs {
        let mut cols = Vec::new();
        let mut idx = r0;
        while idx <= r1 {
            cols.push(idx);
            idx += 2;
        }
        if cols.last().copied() != Some(r1) {
            cols.push(r1);
        }
        let x: Vec<f64> = cols.iter().map(|&i| geo.spans.x[i]).collect();
        let t: Vec<f64> = cols.iter().map(|&i| geo.spans.top[i]).collect();
        let b: Vec<f64> = cols.iter().map(|&i| geo.spans.bottom[i]).collect();
        let mid_y: Vec<f64> = t.iter().zip(b.iter()).map(|(&tv, &bv)| (tv + bv) * 0.5).collect();

        let mut xo = Vec::with_capacity(x.len() + GLOW_EDGE_FACTORS.len() * 2);
        for &f in &GLOW_EDGE_FACTORS {
            xo.push(x[0] - GLOW_PX * f);
        }
        xo.extend_from_slice(&x);
        for &f in GLOW_EDGE_FACTORS.iter().rev() {
            xo.push(x[x.len() - 1] + GLOW_PX * f);
        }

        let mut strip = Vec::with_capacity(xo.len() * 2);
        for layer in 0..GLOW_LAYERS {
            let pad = GLOW_PX * ((GLOW_LAYERS - layer) as f64) / (GLOW_LAYERS as f64);
            let pad_sq = pad * pad;
            strip.clear();
            for &xv in &xo {
                let mut to = f64::INFINITY;
                let mut bo = f64::NEG_INFINITY;
                for j in 0..x.len() {
                    let dx = x[j] - xv;
                    if dx.abs() <= pad {
                        let rise = (pad_sq - dx * dx).max(0.0).sqrt();
                        to = to.min(t[j] - rise);
                        bo = bo.max(b[j] + rise);
                    }
                }
                let (ty_v, by_v) = if bo.is_finite() {
                    (to.min(bo), bo)
                } else {
                    let m = interp_clamped(xv, &x, &mid_y);
                    (m, m)
                };
                strip.push(tf.pt(xv, ty_v));
                strip.push(tf.pt(xv, by_v));
            }
            draw.triangle_strip(&strip, col)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_eye(
    tf: &FaceTransform,
    ex: f64,
    ey: f64,
    w: f64,
    h: f64,
    geo: &EyeGeo,
    gx: f64,
    gy: f64,
    col_top: Rgb,
    col_bottom: Rgb,
    shimmer: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let y0 = ey - h * 0.5;
    let mut band_cols = [0u32; BANDS];
    for (k, slot) in band_cols.iter_mut().enumerate() {
        *slot = rgba(
            mix(col_top, col_bottom, (k as f64 + 0.5) / (BANDS as f64)),
            1.0,
        );
    }
    let runs = visible_runs(&geo.spans.visible);
    for (r0, r1) in runs {
        let len = r1 - r0 + 1;
        let mut strip = Vec::with_capacity(len * 2);
        for (k, &band_col) in band_cols.iter().enumerate() {
            let lo = if k == 0 {
                f64::NEG_INFINITY
            } else {
                y0 + h * (k as f64) / (BANDS as f64)
            };
            let hi = if k + 1 == BANDS {
                f64::INFINITY
            } else {
                y0 + h * ((k + 1) as f64) / (BANDS as f64)
            };
            let mut max_span = 0.0f64;
            strip.clear();
            for j in r0..=r1 {
                let tv = clamp(geo.spans.top[j], lo, hi);
                let bv = clamp(geo.spans.bottom[j], lo, hi);
                max_span = max_span.max(bv - tv);
                let xv = geo.spans.x[j];
                strip.push(tf.pt(xv, tv));
                strip.push(tf.pt(xv, bv));
            }
            if max_span > 0.05 {
                draw.triangle_strip(&strip, band_col)?;
            }
        }
    }
    for (fx, fy, rx, ry, a) in [
        (0.3, 0.25, 0.1, 0.078, 0.86),
        (0.42, 0.36, 0.042, 0.036, 0.5),
    ] {
        let px = ex - w * 0.5 + w * fx - gx * 6.0;
        let py = y0 + h * fy - gy * 4.0;
        let mut best_i = 0usize;
        let mut best_d = f64::INFINITY;
        for (i, &xv) in geo.spans.x.iter().enumerate() {
            let d = (xv - px).abs();
            if d < best_d {
                best_d = d;
                best_i = i;
            }
        }
        if geo.spans.visible[best_i]
            && geo.spans.top[best_i] + h * ry < py
            && py < geo.spans.bottom[best_i] - h * ry
        {
            draw_ellipse_face(
                tf,
                px,
                py,
                w * rx,
                h * ry,
                ui_paint::color(255, 255, 255, (255.0 * a * shimmer).clamp(0.0, 255.0) as u8),
                draw,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_special_eye(
    tf: &FaceTransform,
    model: &FaceModel,
    shape: EyeShape,
    side: i32,
    ex: f64,
    ey: f64,
    col_eye: Rgb,
    glow_c: Rgb,
    glow_a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let big = 1.6;
    match shape {
        EyeShape::Star => {
            let k = clamp((model.clock - model.star_from) / 0.16, 0.0, 1.0);
            let s = ease_out_back(k) * big;
            let rot = (model.clock * 9.0 + f64::from(side)).sin() * 0.18;
            let star = |grow: f64| -> Vec<(f64, f64)> {
                (0..10)
                    .map(|i| {
                        let r = if i % 2 == 1 { 13.0 } else { 30.0 } * s * grow;
                        let a = -PI * 0.5 + (i as f64) * PI / 5.0 + rot;
                        (ex + a.cos() * r, ey + a.sin() * r)
                    })
                    .collect()
            };
            let halo = mix(glow_c, col_eye, 0.45);
            for (grow, a) in [(1.5, 0.22), (1.3, 0.45), (1.13, 0.8)] {
                draw_poly_face(tf, &star(grow), halo, a * glow_a / 0.58, draw)?;
            }
            draw_poly_face(tf, &star(1.0), col_eye, 1.0, draw)?;
        }
        EyeShape::Heart => {
            let s = 25.0 * big * (1.0 + (model.clock * 11.0).sin() * 0.08);
            let heart = |grow: f64| -> Vec<(f64, f64)> {
                (0..40)
                    .map(|i| {
                        let t = (i as f64) / 40.0 * 2.0 * PI;
                        let x = ex + t.sin().powi(3) * s * grow;
                        let y = ey + 4.0
                            - (13.0 * t.cos()
                                - 5.0 * (2.0 * t).cos()
                                - 2.0 * (3.0 * t).cos()
                                - (4.0 * t).cos())
                                / 16.0
                                * s
                                * grow;
                        (x, y)
                    })
                    .collect()
            };
            for (grow, a) in [(1.45, 0.22), (1.25, 0.45), (1.1, 0.8)] {
                draw_poly_face(tf, &heart(grow), (255.0, 110.0, 155.0), a, draw)?;
            }
            draw_poly_face(tf, &heart(1.0), (255.0, 120.0, 165.0), 1.0, draw)?;
        }
    }
    Ok(())
}

fn draw_wheel(
    model: &FaceModel,
    rect: Rect,
    ink: Rgb,
    body: Rgb,
    glow: Rgb,
    effort: f64,
    draw: &mut dyn Draw,
) -> Result<(f64, f64, f64), Error> {
    let dv = clamp(model.spring(SpringId::Drive).v, 0.0, 1.2);
    let cx = f64::from(rect.x) + f64::from(rect.width) * 0.5;
    let cy = f64::from(rect.y) + f64::from(rect.height) + WHEEL_DROP + (1.0 - dv.min(1.0)) * WHEEL_HIDE;
    let top = cy - WHEEL_R - WHEEL_RIM;
    if dv < 0.02 || top >= f64::from(rect.y) + f64::from(rect.height) {
        return Ok((top, cy, 0.0));
    }
    let a = clamp(dv, 0.0, 1.0);
    let center = pt(cx, cy);
    let inner = WHEEL_R - WHEEL_RIM;
    let outer = WHEEL_R + WHEEL_RIM;
    for (pad, al) in [(9.0, 0.08), (5.0, 0.12), (2.0, 0.18)] {
        draw.ring(Ring {
            center,
            inner: float(inner - pad),
            outer: float(outer + pad),
            start: 180.0,
            end: 360.0,
            segments: 48,
            color: rgba(glow, al * a),
        })?;
    }
    draw.ring(Ring {
        center,
        inner: float(inner),
        outer: float(outer),
        start: 180.0,
        end: 360.0,
        segments: 48,
        color: ui_paint::color(20, 20, 20, (250.0 * a) as u8),
    })?;
    let turn_max = wheel_turn_max();
    let mut turn = turn_max * (WHEEL_TURN_GAIN * model.spring(SpringId::Steer).v / turn_max).tanh();
    if effort > 0.2 {
        turn += (model.clock * 43.0).sin() * 1.6 * effort;
    }
    for r in [inner, outer] {
        draw.ring(Ring {
            center,
            inner: float(r - 1.2),
            outer: float(r + 1.2),
            start: 180.0,
            end: 360.0,
            segments: 48,
            color: rgba(ink, 0.7 * a),
        })?;
    }
    let th = turn.to_radians();
    let sx = cx + th.sin() * WHEEL_R;
    let sy = cy - th.cos() * WHEEL_R;
    // Rotated 12 o'clock stripe (`draw_rectangle_pro` centered at `(sx, sy)`).
    let hw = 4.5;
    let hh = WHEEL_RIM + 1.0;
    let ct = th.cos();
    let st = th.sin();
    let corner = |lx: f64, ly: f64| pt(sx + ct * lx - st * ly, sy + st * lx + ct * ly);
    let stripe = [
        corner(-hw, -hh),
        corner(-hw, hh),
        corner(hw, -hh),
        corner(hw, hh),
    ];
    draw.triangle_strip(&stripe, rgba(ink, 0.95 * a))?;

    let lift = 1.0 - clamp(model.spring(SpringId::Hands).v, 0.0, 1.0);
    let squeeze = clamp(model.spring(SpringId::Grip).v, -1.0, 1.5);
    let grip = if squeeze.abs() > 1e-3 {
        1.0 + GRIP_GROW * squeeze
    } else {
        1.0
    };
    let buckle = clamp(model.spring(SpringId::PBuckle).v, 0.0, 1.0);
    for side in [-1i32, 1i32] {
        let sf = f64::from(side);
        let ang = (turn + sf * HAND_AT).to_radians();
        let hx = cx + ang.sin() * WHEEL_R + sf * lift * 14.0
            + (model.clock * 37.0 + sf).sin() * 1.2 * effort;
        let hy = cy - ang.cos() * WHEEL_R - lift * 34.0
            + (model.clock * 9.0 + sf).sin() * 3.0 * lift;
        let ha = a * (1.0 - 0.25 * lift) * if side < 0 { 1.0 - buckle } else { 1.0 };
        if ha < 0.02 {
            continue;
        }
        draw.circle(pt(hx, hy), float(18.0 * grip), rgba(glow, 0.16 * ha))?;
        draw.circle(pt(hx, hy), float(HAND_R * grip), rgba(body, ha))?;
        draw.circle(
            pt(hx - sf * 7.0 * grip, hy - 8.0 * grip),
            float(6.0 * grip),
            rgba(ink, ha),
        )?;
    }
    Ok((top, cy, a))
}

fn draw_centered_text(
    txt: &str,
    x: f64,
    y: f64,
    size: f64,
    col: u32,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let size_f = float(size);
    let tw = draw.measure(FONT, txt, size_f, 0.0);
    draw.text(TextDraw {
        font: FONT,
        text: txt,
        position: pt(x - f64::from(tw.x) * 0.5, y - f64::from(tw.y) * 0.5),
        size: size_f,
        spacing: 0.0,
        color: col,
    })
}

fn draw_digit(
    ch: Option<char>,
    x: f64,
    y: f64,
    size: f64,
    ink: Rgb,
    a: f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    if let Some(c) = ch {
        if a > 0.01 {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            draw_centered_text(s, x, y, size, rgba(ink, a.min(1.0)), draw)?;
        }
    }
    Ok(())
}

fn intersect_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    Rect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn draw_speed(
    p: &Particle,
    eye: Rgb,
    rect: Rect,
    glow_id: Option<u32>,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let t0 = p.delay + SPEED_SHUT_S;
    if p.age < t0 {
        return Ok(());
    }
    let d = p.direction;
    let t = p.age - p.since.max(t0);
    let accent = if d == 0 {
        eye
    } else if d > 0 {
        OK_GREEN
    } else {
        AMBER
    };
    let new_str = format!("{}", p.value.round_ties_even() as i64);
    let old_str = if p.prev > 0.0 {
        format!("{}", p.prev.round_ties_even() as i64)
    } else {
        String::new()
    };
    let new_chars: Vec<char> = new_str.chars().collect();
    let old_chars: Vec<char> = old_str.chars().collect();
    let n = new_chars.len();
    let out = clamp(1.0 - (p.life - p.age - SPEED_SHUT_S) / SPEED_OUT_S, 0.0, 1.0);
    if out >= 1.0 {
        return Ok(());
    }
    let grow = ease_out_back(clamp((p.age - t0) / 0.3, 0.0, 1.0));
    let pop = if d != 0 {
        1.0 + 0.08 * (1.0 - t / 0.35).max(0.0).powi(2)
    } else {
        1.0
    };
    let size = SPEED_FONT * pop * (0.7 + 0.3 * grow) * (1.0 - 0.35 * ease_in_out_sine(out));
    let fade_all = clamp((p.age - t0) / 0.12, 0.0, 1.0) * (1.0 - out);
    let cell = f64::from(draw.measure(FONT, "0", float(size), 0.0).x);
    let x = f64::from(rect.x) + f64::from(rect.width) * 0.5 + p.x;
    let yc = f64::from(rect.y) + f64::from(rect.height) * 0.5 + EYE_Y + p.y;
    let y = yc - DIGIT_DROP * size;
    let half = (n as f64) * cell * 0.5;
    let flare = (1.0 - t / 0.6).max(0.0);
    draw_blob_screen(
        glow_id,
        x,
        yc,
        half * 2.0 + 110.0,
        size * 1.4,
        accent,
        (0.18 + 0.32 * flare) * fade_all,
        draw,
    )?;
    let ink = if d != 0 {
        mix(accent, eye, ease_in_out_sine(clamp(t / 0.9, 0.0, 1.0)))
    } else {
        eye
    };
    let win = DIGIT_HALF * size;
    let shift = 2.0 * win + 2.0;

    let outer_clip = Rect {
        x: rect.x.trunc(),
        y: rect.y.trunc(),
        width: rect.width.trunc(),
        height: rect.height.trunc(),
    };
    let odo_clip = intersect_rect(
        outer_clip,
        Rect {
            x: float((x - half - 8.0).trunc()),
            y: float((yc - win).trunc()),
            width: float((half * 2.0 + 16.0).trunc()),
            height: float((2.0 * win).trunc()),
        },
    );
    draw.scissor(Some(odo_clip))?;
    let digit_result = (|| -> Result<(), Error> {
        let count = n.max(old_chars.len());
        let df = f64::from(d);
        for i in 0..count {
            let nd = if i < n {
                Some(new_chars[n - 1 - i])
            } else {
                None
            };
            let od = if i < old_chars.len() {
                Some(old_chars[old_chars.len() - 1 - i])
            } else {
                None
            };
            let cx = x + half - (i as f64 + 0.5) * cell;
            if d == 0 {
                let e = ease_out_back(clamp(
                    (t - ((n - 1 - i) as f64) * 0.09) / 0.45,
                    0.0,
                    1.0,
                ));
                draw_digit(nd, cx, y - shift * (1.0 - e), size, eye, fade_all, draw)?;
            } else if nd == od {
                draw_digit(nd, cx, y, size, eye, fade_all, draw)?;
            } else {
                let e = ease_out_back(clamp((t - (i as f64) * 0.07) / SPEED_ROLL_S, 0.0, 1.0));
                draw_digit(od, cx, y - df * shift * e, size, eye, fade_all, draw)?;
                draw_digit(nd, cx, y + df * shift * (1.0 - e), size, ink, fade_all, draw)?;
            }
        }
        Ok(())
    })();
    draw.scissor(Some(outer_clip))?;
    digit_result?;

    let top = yc - win - 4.0;
    if d != 0 && t < 1.3 {
        let env = (t / 0.15).min(1.0) * clamp((1.3 - t) / 0.35, 0.0, 1.0) * fade_all;
        let df = f64::from(d);
        for j in 0..3 {
            let ph = fract(t * 1.6 + (j as f64) / 3.0);
            let cy = top - 8.0 - (if d > 0 { ph } else { 1.0 - ph }) * 30.0;
            draw_ribbon_screen(
                &[
                    (x - 14.0, cy + df * 6.0),
                    (x, cy - df * 6.0),
                    (x + 14.0, cy + df * 6.0),
                ],
                5.0,
                accent,
                env * (ph * PI).sin(),
                draw,
            )?;
        }
    } else if d == 0 && t > 0.2 && t < 1.1 {
        let k = (t - 0.2) / 0.9;
        let r = 14.0 * (k * PI).sin();
        for side in [-1.0f64, 1.0f64] {
            let sx = x + side * (half + 6.0);
            let sy = top + 6.0;
            let pts: Vec<Point> = (0..8)
                .map(|j| {
                    let rad = if j % 2 == 0 { r } else { r * 0.3 };
                    let a = (j as f64) * PI / 4.0 + k * 2.0;
                    pt(sx + a.cos() * rad, sy + a.sin() * rad)
                })
                .collect();
            draw_poly_screen(&pts, rgba(eye, fade_all), draw)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_props(
    tf: &FaceTransform,
    model: &FaceModel,
    eye: Rgb,
    glow: Rgb,
    glow_id: Option<u32>,
    eye_edge: (Option<f64>, Option<f64>),
    above_wheel: &impl Fn(f64, f64, f64) -> f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let eye_top = EYE_Y - model.spring(SpringId::H).v * EYE_SCALE.1 * 0.5;

    // Sunglasses
    let v = clamp(model.spring(SpringId::PShades).v, 0.0, 1.15);
    if v > 0.01 {
        let lw = (model.spring(SpringId::W).v * EYE_SCALE.0 * 1.3).max(70.0);
        let lh = (model.spring(SpringId::H).v * EYE_SCALE.1 * 0.8).max(40.0);
        let y = EYE_Y + (1.0 - v.min(1.0)) * -70.0;
        let a = clamp(v, 0.0, 1.0);
        for s in [-1.0f64, 1.0f64] {
            let rx = s * GAP - lw * 0.5;
            let ry = y - lh * 0.5;
            draw_rounded_rect_face(
                tf,
                rx,
                ry,
                lw,
                lh,
                0.35,
                8,
                ui_paint::color(5, 5, 5, (255.0 * a) as u8),
                draw,
            )?;
            draw_rounded_rect_lines_face(tf, rx, ry, lw, lh, 0.35, 8, 4.5, rgba(eye, a), draw)?;
            let gk = fract(model.clock * 0.55);
            let gx0 = rx + 10.0 + gk * (lw - 30.0);
            draw.line(
                tf.pt(gx0, ry + 8.0),
                tf.pt(gx0 - 12.0, ry + lh - 8.0),
                float(4.0 * tf.avg_scale()),
                rgba(eye, a * 0.7),
            )?;
        }
        let bridge = quad_curve(-GAP + lw * 0.5, y - 6.0, 0.0, y - 15.0, GAP - lw * 0.5, y - 6.0, 8);
        draw_stroke_face(tf, &bridge, 4.5, eye, a, draw)?;
    }

    // Question mark
    let v = model.spring(SpringId::PQuest).v;
    if v > 0.01 {
        let sign = if model.spring(SpringId::Er).v >= 0.0 {
            1.0
        } else {
            -1.0
        };
        let x = sign * (GAP + 70.0);
        let size = 40.0 * v.max(0.01) * tf.avg_scale();
        let pos = tf.pt(x, -80.0);
        draw_centered_text(
            "?",
            f64::from(pos.x),
            f64::from(pos.y),
            size,
            rgba(eye, clamp(v, 0.0, 1.0)),
            draw,
        )?;
    }

    // Light bulb
    let v = model.spring(SpringId::PBulb).v;
    if v > 0.01 {
        let on = 0.6 + 0.4 * (model.clock * 12.0).sin();
        let x = 152.0;
        let y = -84.0;
        let s = v.max(0.01);
        let a = clamp(v, 0.0, 1.0);
        draw_blob_face(
            tf,
            glow_id,
            x,
            y - 6.0 * s,
            70.0 * s,
            70.0 * s,
            (255.0, 230.0, 120.0),
            0.5 * on * a,
            draw,
        )?;
        draw.circle(
            tf.pt(x, y - 6.0 * s),
            float(13.0 * s * tf.avg_scale()),
            ui_paint::color(255, 225, 110, (255.0 * a * (0.6 + 0.35 * on)) as u8),
        )?;
        draw_rounded_rect_face(
            tf,
            x - 6.0 * s,
            y + 6.0 * s,
            12.0 * s,
            9.0 * s,
            0.0,
            1,
            rgba(eye, a),
            draw,
        )?;
        for ang in [-2.5f64, -1.57, -0.64] {
            draw.line(
                tf.pt(x + ang.cos() * 20.0 * s, y - 6.0 * s + ang.sin() * 20.0 * s),
                tf.pt(x + ang.cos() * 27.0 * s, y - 6.0 * s + ang.sin() * 27.0 * s),
                float(3.0 * tf.avg_scale()),
                rgba(eye, a),
            )?;
        }
    }

    // Nightcap
    let v = model.spring(SpringId::PNightcap).v;
    if v > 0.01 {
        let s = 1.3 * v.max(0.01);
        let y0 = eye_top + 8.0;
        let tilt = 0.08 + (model.clock * 0.9).sin() * 0.04;
        let ct = tilt.cos();
        let st = tilt.sin();
        let tp = |px: f64, py: f64| -> (f64, f64) {
            (px * s * ct - py * s * st, y0 + px * s * st + py * s * ct)
        };
        let mut outline = vec![tp(-46.0, 6.0)];
        for &(qx, qy) in &quad_curve(-46.0, 6.0, -30.0, -42.0, 20.0, -46.0, 8)[1..] {
            outline.push(tp(qx, qy));
        }
        for &(qx, qy) in &quad_curve(20.0, -46.0, 58.0, -46.0, 72.0, -16.0, 8)[1..] {
            outline.push(tp(qx, qy));
        }
        for &(qx, qy) in &quad_curve(72.0, -16.0, 42.0, -22.0, 46.0, 6.0, 8)[1..] {
            outline.push(tp(qx, qy));
        }
        let a = clamp(v, 0.0, 1.0);
        draw_poly_face(tf, &outline, (6.0, 6.0, 6.0), a, draw)?;
        let mut closed = outline.clone();
        closed.push(outline[0]);
        draw_stroke_face(tf, &closed, 4.5, eye, a, draw)?;
        let (px, py) = tp(74.0, -12.0);
        draw.circle(tf.pt(px, py), float(7.0 * s * tf.avg_scale()), rgba(eye, a))?;
    }

    draw_worn_props(tf, model, eye, glow, glow_id, eye_top, eye_edge, above_wheel, draw)
}

#[allow(clippy::too_many_arguments)]
fn draw_worn_props(
    tf: &FaceTransform,
    model: &FaceModel,
    eye: Rgb,
    glow: Rgb,
    glow_id: Option<u32>,
    eye_top: f64,
    eye_edge: (Option<f64>, Option<f64>),
    above_wheel: &impl Fn(f64, f64, f64) -> f64,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let ink: Rgb = (6.0, 6.0, 6.0);

    // Headphones
    let v = clamp(model.spring(SpringId::PPhones).v, 0.0, 1.1);
    if v > 0.01 {
        let a = clamp(v, 0.0, 1.0);
        let dy = (1.0 - v.min(1.0)) * -70.0;
        let thump = (-(model.clock - model.beat_at).max(0.0) * 9.0).exp();
        let cw = 40.0 * (1.0 + 0.06 * thump);
        let ch = 54.0 * (1.0 + 0.06 * thump);
        let rest = GAP + model.spring(SpringId::W).v * EYE_SCALE.0 * 0.5;
        let xl = -(eye_edge.0.unwrap_or(rest).max(rest - 30.0) + cw * 0.5 + 8.0);
        let xr = eye_edge.1.unwrap_or(rest).max(rest - 30.0) + cw * 0.5 + 8.0;
        let cy = EYE_Y + 4.0 + dy;
        let top = cy - ch * 0.5 - 2.0;
        let apex = eye_top - 30.0 + dy;
        let k = (apex - 0.25 * top) / 0.75;
        let band: Vec<(f64, f64)> = (0..=24)
            .map(|i| {
                let t = (i as f64) / 24.0;
                let om = 1.0 - t;
                let x = xl * (om.powi(3) + 3.0 * om * om * t)
                    + xr * (3.0 * om * t * t + t.powi(3));
                let y = top * (om.powi(3) + t.powi(3))
                    + k * (3.0 * om * om * t + 3.0 * om * t * t);
                (x, y)
            })
            .collect();
        draw_ribbon_face(tf, &band, 14.0, glow, 0.18 * a, draw)?;
        draw_stroke_face(tf, &band, 6.5, eye, a, draw)?;
        draw_stroke_face(tf, &band[4..band.len() - 4], 2.0, ink, 0.8 * a, draw)?;
        for x in [xl, xr] {
            draw_blob_face(
                tf,
                glow_id,
                x,
                cy,
                cw * 2.2,
                ch * 1.6,
                glow,
                (0.2 + 0.25 * thump) * a,
                draw,
            )?;
            draw_rounded_rect_face(
                tf,
                x - cw * 0.5,
                cy - ch * 0.5,
                cw,
                ch,
                1.0,
                12,
                rgba(ink, a),
                draw,
            )?;
            draw_rounded_rect_lines_face(
                tf,
                x - cw * 0.5,
                cy - ch * 0.5,
                cw,
                ch,
                1.0,
                12,
                4.0,
                rgba(eye, a),
                draw,
            )?;
            draw_rounded_rect_face(
                tf,
                x - cw * 0.27,
                cy - ch * 0.3,
                cw * 0.54,
                ch * 0.6,
                1.0,
                10,
                rgba(eye, (0.5 + 0.45 * thump) * a),
                draw,
            )?;
        }
    }

    // Hazard beacon
    let v = clamp(model.spring(SpringId::PBeacon).v, 0.0, 1.15);
    if v > 0.01 {
        let a = clamp(v, 0.0, 1.0);
        let s = v.max(0.01);
        let x = 0.0;
        let y = eye_top - 22.0;
        let turn = model.clock * 7.5;
        let on = 0.5 + 0.5 * turn.cos();
        draw_blob_face(
            tf,
            glow_id,
            x,
            y - 10.0 * s,
            120.0 * s,
            70.0 * s,
            RED_GLOW,
            0.45 * on * a,
            draw,
        )?;
        for side in [-1.0f64, 1.0f64] {
            let phase = if side > 0.0 { 0.0 } else { PI };
            let k = clamp((turn - phase).cos(), 0.0, 1.0);
            if k > 0.02 {
                draw_poly_face(
                    tf,
                    &[
                        (x + side * 10.0 * s, y - 12.0 * s),
                        (x + side * 86.0 * s, y - 40.0 * s),
                        (x + side * 86.0 * s, y + 10.0 * s),
                    ],
                    RED_GLOW,
                    0.12 * k * a,
                    draw,
                )?;
                draw_poly_face(
                    tf,
                    &[
                        (x + side * 10.0 * s, y - 12.0 * s),
                        (x + side * 70.0 * s, y - 24.0 * s),
                        (x + side * 70.0 * s, y - 2.0 * s),
                    ],
                    RED_GLOW,
                    0.22 * k * a,
                    draw,
                )?;
            }
        }
        draw_sector_face(
            tf,
            x,
            y - 4.0 * s,
            15.0 * s,
            180.0,
            360.0,
            20,
            rgba(mix(RED_GLOW, (255.0, 220.0, 210.0), 0.4 * on), a),
            draw,
        )?;
        draw.circle(
            tf.pt(x - 5.0 * s, y - 11.0 * s),
            float(3.5 * s * tf.avg_scale()),
            rgba((255.0, 240.0, 235.0), 0.8 * a),
        )?;
        draw_rounded_rect_face(
            tf,
            x - 19.0 * s,
            y - 5.0 * s,
            38.0 * s,
            10.0 * s,
            0.4,
            6,
            rgba(ink, a),
            draw,
        )?;
        draw_rounded_rect_lines_face(
            tf,
            x - 19.0 * s,
            y - 5.0 * s,
            38.0 * s,
            10.0 * s,
            0.4,
            6,
            3.0,
            rgba(eye, a),
            draw,
        )?;
    }

    // DM whistle
    let v = clamp(model.spring(SpringId::PWhistle).v, 0.0, 1.15);
    if v > 0.01 {
        let a = clamp(v, 0.0, 1.0);
        let s = 1.2 * v.max(0.01);
        let x = 0.0;
        let y = above_wheel(x, 58.0, 17.0 * s);
        let blow = (model.clock * 9.0).sin() > 0.0;
        draw_rounded_rect_face(
            tf,
            x - 22.0 * s,
            y - 5.0 * s,
            22.0 * s,
            10.0 * s,
            0.5,
            6,
            rgba(ink, a),
            draw,
        )?;
        draw_rounded_rect_lines_face(
            tf,
            x - 22.0 * s,
            y - 5.0 * s,
            22.0 * s,
            10.0 * s,
            0.5,
            6,
            3.0,
            rgba(eye, a),
            draw,
        )?;
        let bx = x + 8.0 * s;
        let by = y + 2.0 * s;
        draw.circle(tf.pt(bx, by), float(14.0 * s * tf.avg_scale()), rgba(eye, a))?;
        draw.circle(tf.pt(bx, by), float(10.5 * s * tf.avg_scale()), rgba(ink, a))?;
        draw.circle(
            tf.pt(x + 6.0 * s, y - 6.0 * s),
            float(3.0 * s * tf.avg_scale()),
            rgba(eye, a),
        )?;
        let cord = quad_curve(
            x + 21.0 * s,
            y + 4.0 * s,
            x + 38.0 * s,
            y + 4.0 * s,
            x + 44.0 * s,
            y + 18.0 * s,
            8,
        );
        draw_stroke_face(tf, &cord, 2.5, eye, 0.6 * a, draw)?;
        if blow {
            for (i, ang) in [-0.5f64, 0.0, 0.5].into_iter().enumerate() {
                let r0 = 26.0 * s;
                let r1 = (36.0 + if i == 1 { 4.0 } else { 0.0 }) * s;
                draw_stroke_face(
                    tf,
                    &[
                        (bx + ang.cos() * r0, by - 4.0 * s + ang.sin() * r0),
                        (bx + ang.cos() * r1, by - 4.0 * s + ang.sin() * r1),
                    ],
                    4.0,
                    eye,
                    a,
                    draw,
                )?;
            }
        }
    }

    // Seatbelt buckle
    let v = clamp(model.spring(SpringId::PBuckle).v, 0.0, 1.15);
    if v > 0.01 {
        let a = clamp(v, 0.0, 1.0);
        let z = 1.35;
        let hx = -GAP - 78.0;
        let hy = 30.0 + (1.0 - v.min(1.0)) * 100.0;
        let wob = (model.clock * 15.0).sin() * 0.22;
        let strap = [
            (hx + 2.0 * z, hy + 8.0 * z),
            (hx - 12.0 * z, hy + 46.0 * z),
            (hx - 26.0 * z, hy + 100.0 * z),
        ];
        draw_ribbon_face(tf, &strap, 13.0 * z, (96.0, 98.0, 110.0), a, draw)?;
        draw_stroke_face(tf, &strap, 2.5, eye, 0.5 * a, draw)?;
        let dx = wob.sin();
        let dy = -wob.cos();
        let tip = (hx + dx * 26.0 * z, hy + dy * 26.0 * z);
        let at = |u: f64, w: f64| -> (f64, f64) {
            (tip.0 + dx * u * z - dy * w * z, tip.1 + dy * u * z + dx * w * z)
        };
        let plate = [
            at(-14.0, -9.0),
            at(12.0, -7.0),
            at(14.0, 0.0),
            at(12.0, 7.0),
            at(-14.0, 9.0),
        ];
        draw_poly_face(tf, &plate, (210.0, 214.0, 224.0), a, draw)?;
        let mut closed = plate.to_vec();
        closed.push(plate[0]);
        draw_stroke_face(tf, &closed, 2.5, eye, a, draw)?;
        let slot = [at(2.0, -4.0), at(8.0, -4.0), at(8.0, 4.0), at(2.0, 4.0)];
        draw_poly_face(tf, &slot, ink, a, draw)?;
        let body = mix(eye, glow, BOTTOM_MIX);
        draw.circle(tf.pt(hx, hy), float(18.0 * z * tf.avg_scale()), rgba(glow, 0.16 * a))?;
        draw.circle(tf.pt(hx, hy), float(13.0 * z * tf.avg_scale()), rgba(body, a))?;
        draw.circle(
            tf.pt(hx + 7.0 * z, hy - 8.0 * z),
            float(6.0 * z * tf.avg_scale()),
            rgba(eye, a),
        )?;
    }

    Ok(())
}

fn draw_particles(
    tf: &FaceTransform,
    model: &FaceModel,
    eye: Rgb,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    for p in &model.parts {
        let k = p.age / p.life;
        match p.kind {
            ParticleKind::Spark => {
                let tw = 0.75 + 0.25 * (p.age * 26.0 + p.phase).sin();
                let r = p.size * (0.5 + ((k * 3.0).min(1.0) * PI * 0.5).sin() * 0.6) * tw;
                let pts: Vec<(f64, f64)> = (0..8)
                    .map(|i| {
                        let rad = if i % 2 == 0 { r } else { r * 0.28 };
                        let a = (i as f64) * PI / 4.0 + k * 3.0;
                        (p.x + a.cos() * rad, p.y + a.sin() * rad)
                    })
                    .collect();
                draw_poly_face(
                    tf,
                    &pts,
                    mix(eye, (255.0, 255.0, 255.0), 0.4),
                    (1.0 - k) * 0.95,
                    draw,
                )?;
            }
            ParticleKind::Sweat => {
                let a = if k < 0.15 { k / 0.15 } else { 1.0 - k };
                let c = rgba((150.0, 215.0, 255.0), 0.85 * a);
                draw.circle(
                    tf.pt(p.x, p.y + 2.0),
                    float(7.0 * tf.avg_scale()),
                    c,
                )?;
                draw_poly_face(
                    tf,
                    &[(p.x, p.y - 12.0), (p.x + 6.5, p.y), (p.x - 6.5, p.y)],
                    (150.0, 215.0, 255.0),
                    0.85 * a,
                    draw,
                )?;
            }
            ParticleKind::Z => {
                let a = if k < 0.2 { k / 0.2 } else { (1.0 - k) / 0.8 };
                let size = p.size * (0.7 + k * 0.7) * tf.avg_scale();
                let pos = tf.pt(p.x + (p.age * 2.0 + p.phase).sin() * 6.0, p.y);
                draw_centered_text(
                    "Z",
                    f64::from(pos.x),
                    f64::from(pos.y),
                    size,
                    rgba(eye, 0.85 * a),
                    draw,
                )?;
            }
            ParticleKind::Chev => {
                if p.age < p.delay {
                    continue;
                }
                let kk = clamp((p.age - p.delay) / (p.life - p.delay), 0.0, 1.0);
                let c = mix(eye, (255.0, 190.0, 90.0), 0.35);
                let d = f64::from(p.direction);
                draw_stroke_face(
                    tf,
                    &[
                        (p.x - 5.0 * d, p.y - 10.0),
                        (p.x + 4.0 * d, p.y),
                        (p.x - 5.0 * d, p.y + 10.0),
                    ],
                    4.0,
                    c,
                    (1.0 - kk) * 0.85,
                    draw,
                )?;
            }
            ParticleKind::Note => {
                let a = if k < 0.2 {
                    k / 0.2
                } else {
                    1.0 - (k - 0.2) / 0.8
                };
                let x = p.x + (p.age * 3.0 + p.phase).sin() * 6.0;
                let col = rgba(mix(eye, (255.0, 200.0, 120.0), 0.25), a);
                draw_ellipse_face(tf, x, p.y, 5.2 * p.size, 4.0 * p.size, col, draw)?;
                draw.line(
                    tf.pt(x + 4.4 * p.size, p.y - 1.5),
                    tf.pt(x + 4.4 * p.size, p.y - 19.0 * p.size),
                    float(2.6 * tf.avg_scale()),
                    col,
                )?;
                draw.line(
                    tf.pt(x + 4.4 * p.size, p.y - 19.0 * p.size),
                    tf.pt(x + 11.0 * p.size, p.y - 10.0 * p.size),
                    float(2.6 * tf.avg_scale()),
                    col,
                )?;
            }
            ParticleKind::Heart => {
                let s = p.size;
                let sway = (p.age * 5.0).sin() * 4.0;
                let pts: Vec<(f64, f64)> = (0..20)
                    .map(|i| {
                        let t = (i as f64) / 20.0 * 2.0 * PI;
                        (
                            p.x + sway + t.sin().powi(3) * s,
                            p.y - (13.0 * t.cos()
                                - 5.0 * (2.0 * t).cos()
                                - 2.0 * (3.0 * t).cos()
                                - (4.0 * t).cos())
                                / 16.0
                                * s,
                        )
                    })
                    .collect();
                draw_poly_face(tf, &pts, (255.0, 120.0, 155.0), (1.0 - k) * 0.9, draw)?;
            }
            ParticleKind::Streak => {
                let a = (1.0 - k) * 0.7;
                let d = f64::from(p.direction);
                draw.line(
                    tf.pt(p.x, p.y),
                    tf.pt(p.x + d * 30.0 * p.size, p.y),
                    float(4.0 * tf.avg_scale()),
                    rgba(eye, a),
                )?;
            }
            ParticleKind::Speed => {}
            ParticleKind::Bang => {
                let pop = if k < 0.14 {
                    ease_out_back(k / 0.14)
                } else {
                    1.0
                };
                let aa = if k > 0.75 { (1.0 - k) / 0.25 } else { 1.0 };
                let ss = pop * 1.15;
                draw_rounded_rect_face(
                    tf,
                    p.x - 5.0 * ss,
                    p.y - 26.0 * ss,
                    10.0 * ss,
                    32.0 * ss,
                    1.0,
                    6,
                    rgba(eye, aa),
                    draw,
                )?;
                draw.circle(
                    tf.pt(p.x, p.y + 16.0 * ss),
                    float(5.5 * ss * tf.avg_scale()),
                    rgba(eye, aa),
                )?;
            }
            ParticleKind::Puff => {
                let r = (5.0 + k * 7.0) * p.size;
                for (ox, oy, rr) in [
                    (0.0, 0.0, 1.0),
                    (-r * 0.9, r * 0.3, 0.7),
                    (r * 0.8, r * 0.4, 0.75),
                ] {
                    draw.circle(
                        tf.pt(p.x + ox, p.y + oy),
                        float(r * rr * tf.avg_scale()),
                        rgba(eye, (1.0 - k) * 0.8),
                    )?;
                }
            }
            ParticleKind::Beep => {
                for j in 0..3 {
                    let r = 12.0 + (j as f64) * 10.0 + k * 14.0;
                    let col = rgba(eye, (1.0 - k) * (0.9 - (j as f64) * 0.25));
                    let inner = r - 1.5;
                    let outer = r + 1.5;
                    let segs = 16usize;
                    let mut strip = Vec::with_capacity((segs + 1) * 2);
                    for i in 0..=segs {
                        let deg = 205.0 + (335.0 - 205.0) * (i as f64) / (segs as f64);
                        let rad = deg.to_radians();
                        strip.push(tf.pt(p.x + inner * rad.cos(), p.y + inner * rad.sin()));
                        strip.push(tf.pt(p.x + outer * rad.cos(), p.y + outer * rad.sin()));
                    }
                    draw.triangle_strip(&strip, col)?;
                }
            }
            ParticleKind::Wind => {
                let d = f64::from(p.direction);
                draw.line(
                    tf.pt(p.x, p.y),
                    tf.pt(p.x - d * 30.0, p.y + 3.0),
                    float(3.5 * tf.avg_scale()),
                    rgba(eye, (1.0 - k) * 0.7),
                )?;
                draw.line(
                    tf.pt(p.x - d * 30.0, p.y + 3.0),
                    tf.pt(p.x - d * 38.0, p.y - 4.0),
                    float(3.5 * tf.avg_scale()),
                    rgba(eye, (1.0 - k) * 0.5),
                )?;
            }
            ParticleKind::Skid => {
                for side in [-1.0f64, 1.0f64] {
                    for j in 0..3 {
                        draw_rounded_rect_face(
                            tf,
                            p.x + side * 160.0 - 4.0 - (j as f64) * side * 16.0,
                            p.y - 3.0,
                            10.0,
                            5.0,
                            0.0,
                            1,
                            rgba(eye, (1.0 - k) * 0.5),
                            draw,
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Paint the entire robot face for the current [`FaceModel`] snapshot.
pub fn paint_face(
    model: &FaceModel,
    rect: Rect,
    glow_id: Option<u32>,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    draw.rounded(rect, 0.0, ui_paint::color(0, 0, 0, 255))?;

    let effort = model.effort;
    let shut = clamp((effort - 0.8) / 0.12, 0.0, 1.0);
    let tremble = model.tremble.max(effort * 0.9);

    // Palette
    let (mut eye, mut glow) = (EYE_TOP, GLOW);
    let green = model.spring(SpringId::Green).v;
    eye = mix(eye, GREEN_EYE, green);
    glow = mix(glow, GREEN_GLOW, green);
    let amber = clamp(model.spring(SpringId::Amber).v.max(effort * 0.5), 0.0, 1.0);
    eye = mix(eye, AMBER_EYE, amber);
    glow = mix(glow, AMBER_GLOW, amber);
    let red = clamp(model.spring(SpringId::Red).v, 0.0, 1.0);
    eye = mix(eye, RED_EYE, red);
    glow = mix(glow, RED_GLOW, red);
    let f = clamp(model.spring(SpringId::Flash).v, 0.0, 1.0);
    eye = mix(eye, (255.0, 255.0, 255.0), f);
    glow = mix(glow, (255.0, 245.0, 235.0), f * 0.8);
    let bottom = mix(eye, glow, BOTTOM_MIX);
    let bright = clamp(model.spring(SpringId::Bright).v, 0.0, 1.0);
    let eye_d = mix((0.0, 0.0, 0.0), eye, bright);
    let bottom_d = mix((0.0, 0.0, 0.0), bottom, bright);
    let glow_d = glow;

    // Whole-face motion
    let clock = model.clock;
    let pulse = if model.signal != 0 {
        (1.0 - fract(model.tick_phase) * 3.2).max(0.0)
    } else {
        0.0
    };
    let trem = if tremble != 0.0 {
        ((clock * 57.0).sin() * 1.1 + (clock * 31.0).sin() * 0.7) * tremble
    } else {
        0.0
    };
    let sway_x = vnoise(clock * 0.33, 1.0) * 0.7;
    let sway_y = vnoise(clock * 0.29, 2.0) * 0.5;
    let sway_r = vnoise(clock * 0.23, 3.0) * 0.3;
    let sleep_sway = if model.sleep_stage == 2 {
        (clock * 0.9).sin() * 2.5
    } else {
        0.0
    };
    let ride = if model.engaged && model.sleep_stage == 0 {
        (clock * 2.3).sin() * 0.6 + vnoise(clock * 1.6, 21.0) * 0.9
    } else {
        0.0
    };
    let arc = ((model.spring(SpringId::Hx).vel + model.spring(SpringId::Ex).vel).abs() * 0.025).min(4.0);
    let hx = model.spring(SpringId::Hx).v
        + model.spring(SpringId::Ex).v
        + model.osc_offset(SpringId::Hx)
        + trem
        + sway_x
        + f64::from(model.effort_side) * effort * 16.0;
    let hy = model.spring(SpringId::Hy).v
        + model.spring(SpringId::Ey).v
        + model.osc_offset(SpringId::Hy)
        - model.breath * 2.0
        + sway_y
        + arc
        - pulse * 0.8
        + ride;
    let rot = model.spring(SpringId::Rot).v
        + model.spring(SpringId::Er).v
        + model.osc_offset(SpringId::Rot)
        + sway_r
        + sleep_sway
        + f64::from(model.effort_side) * effort * 5.0;
    let stretch = clamp(-model.spring(SpringId::Hy).vel * 0.00028, -0.11, 0.13);
    let pitch = 1.0 + model.spring(SpringId::Pitch).v;
    let sy = (1.0 + stretch) * (1.0 + model.breath * 0.012) * pitch;
    let sx = (1.0 - stretch * 0.6) * (1.0 + model.breath * 0.005) * pitch;
    let shake_x = vnoise(clock * 91.0, 31.0) * model.shake;
    let shake_y = vnoise(clock * 77.0, 37.0) * model.shake * 0.7;

    if let Some(renderer) = draw.native_renderer() {
        renderer.culling(false);
    }

    let result = (|| -> Result<(), Error> {
        let (wheel_top, _, wheel_on) =
            draw_wheel(model, rect, eye_d, bottom_d, glow_d, effort, draw)?;
        let tx = f64::from(rect.x) + f64::from(rect.width) * 0.5 + hx + shake_x;
        let ty = f64::from(rect.y) + f64::from(rect.height) * 0.5 + hy + shake_y;
        let rad = rot.to_radians();
        let cos_r = rad.cos();
        let sin_r = rad.sin();

        let above_wheel = |mx: f64, my: f64, half: f64| -> f64 {
            if wheel_on < 0.05 {
                my
            } else {
                my.min((wheel_top - WHEEL_GAP - ty - sin_r * sx * mx) / (cos_r * sy).max(0.3) - half)
            }
        };

        let speed = model
            .parts
            .iter()
            .find(|p| p.kind == ParticleKind::Speed && p.age >= p.delay);
        let shut_for_speed = speed.map_or(0.0, |sp| {
            ease_in_out_sine(clamp(
                ((sp.age - sp.delay) / SPEED_SHUT_S).min((sp.life - sp.age) / SPEED_SHUT_S),
                0.0,
                1.0,
            ))
        });

        if shut_for_speed < 1.0 {
            let tf = FaceTransform {
                tx,
                ty,
                rot_deg: rot,
                cos_r,
                sin_r,
                sx: sx * (1.0 - 0.5 * shut_for_speed),
                sy: sy * (1.0 - shut_for_speed),
            };

            // Blush
            let blush = model.spring(SpringId::Blush).v;
            if blush > 0.01 {
                for s in [-1.0f64, 1.0f64] {
                    draw_blob_face(
                        &tf,
                        glow_id,
                        s * 148.0,
                        40.0,
                        84.0,
                        50.0,
                        (255.0, 130.0, 155.0),
                        0.7 * blush * bright,
                        draw,
                    )?;
                }
            }

            let mut glow_a = (0.58
                + model.breath * 0.05
                + pulse * 0.25
                + ((clock * 6.0).sin() * 0.5 + 0.5) * 0.25 * if model.dm { 1.0 } else { 0.0 })
                * bright;
            glow_a *= 1.0 + vnoise(clock * 3.0, 6.0) * 0.03;
            let shimmer = 0.92 + vnoise(clock * 2.4, 8.0) * 0.08;
            let relaxed = (1.0 - model.attn) * 0.14;
            let shape = model.eye_shape.or_else(|| {
                (clock < model.star_until).then_some(EyeShape::Star)
            });

            struct EyeRender {
                side: i32,
                ex: f64,
                ey: f64,
                w: f64,
                h: f64,
                gx: f64,
                gy: f64,
                up_base: f64,
                wink: f64,
                geo: Option<EyeGeo>,
            }
            let mut eyes = Vec::with_capacity(2);
            for side in [-1i32, 1i32] {
                let left = side < 0;
                let sf = f64::from(side);
                let gx = model.spring(if left { SpringId::GxL } else { SpringId::GxR }).v;
                let gy = model.spring(if left { SpringId::GyL } else { SpringId::GyR }).v;
                let gvel = model.spring(if left { SpringId::GxL } else { SpringId::GxR }).vel;
                let blink = if left { model.blink_l } else { model.blink_r };
                let wink = model.spring(if left { SpringId::WL } else { SpringId::WR }).v;
                let ex = sf * (GAP - gx.abs() * GAP * 0.05) + gx * GAP * 0.22;
                let ey = EYE_Y + gy * 16.0 + blink * 3.0;
                if let Some(sh) = shape {
                    draw_special_eye(&tf, model, sh, side, ex, ey, eye_d, glow_d, glow_a, draw)?;
                    continue;
                }
                let persp = 1.0 + sf * gx * 0.07 - sf * model.spring(SpringId::Asym).v;
                let sacc = (gvel.abs() * 0.011).min(0.07);
                let squash = blink * 0.1;
                let w = model.spring(SpringId::W).v
                    * EYE_SCALE.0
                    * persp
                    * (1.0 + sacc + squash * 0.6)
                    * if left { 1.012 } else { 1.0 };
                let h = model.spring(SpringId::H).v
                    * EYE_SCALE.1
                    * persp
                    * (1.0 - squash)
                    * (1.0 - sacc * 0.4)
                    * (1.0 + model.breath * 0.008)
                    * if left { 1.0 } else { 1.008 };
                let lid_gaze = gy.max(0.0) * 0.17 - (-gy).max(0.0) * 0.06;
                let flutter = vnoise(clock * 2.2, if left { 7.0 } else { 11.0 }) * 0.006
                    + if tremble != 0.0 {
                        (clock * 40.0 + sf).sin() * 0.012
                    } else {
                        0.0
                    };
                let up_base = clamp(
                    model.spring(SpringId::Up).v
                        + relaxed
                        + lid_gaze
                        + flutter
                        + wink * 1.1
                        + effort * 0.3
                        + shut * 0.7,
                    0.0,
                    1.0,
                );
                let up = up_base + (1.0 - up_base) * blink;
                let low = model.spring(SpringId::Low).v
                    + blink * 0.08
                    + (-gy).max(0.0) * 0.04
                    + wink * 0.25
                    + effort * 0.12;
                let geo = eye_geometry(
                    model,
                    side,
                    ex,
                    ey,
                    w,
                    h,
                    up,
                    low,
                    model.spring(SpringId::Tilt).v + effort * 0.4,
                );
                eyes.push(EyeRender {
                    side,
                    ex,
                    ey,
                    w,
                    h,
                    gx,
                    gy,
                    up_base,
                    wink,
                    geo,
                });
            }

            let mut eye_edge = (None, None);
            for e in &eyes {
                let edge = f64::from(e.side) * e.ex + e.w * 0.5;
                if e.side < 0 {
                    eye_edge.0 = Some(edge);
                } else {
                    eye_edge.1 = Some(edge);
                }
            }

            for e in &eyes {
                if let Some(geo) = &e.geo {
                    draw_eye_glow(&tf, geo, glow_d, glow_a, draw)?;
                }
            }
            for e in &eyes {
                let left = e.side < 0;
                if let Some(geo) = &e.geo {
                    draw_eye(
                        &tf,
                        e.ex,
                        e.ey,
                        e.w,
                        e.h,
                        geo,
                        e.gx,
                        e.gy,
                        eye_d,
                        bottom_d,
                        shimmer,
                        draw,
                    )?;
                }
                let closed = clamp((e.up_base - 0.9) / 0.08, 0.0, 1.0);
                if closed > 0.0 {
                    let pts = if model.squeeze || shut > 0.5 {
                        let d = if left { 1.0 } else { -1.0 };
                        vec![
                            (e.ex - d * e.w * 0.22, e.ey - 11.0),
                            (e.ex + d * e.w * 0.2, e.ey + 4.0),
                            (e.ex - d * e.w * 0.22, e.ey + 19.0),
                        ]
                    } else {
                        let happy = model.spring(SpringId::Smile).v > 0.5 || e.wink > 0.5;
                        let yy = if happy {
                            e.ey + 6.0
                        } else {
                            e.geo.as_ref().map_or(e.ey + e.h * 0.3, |g| g.bottom_max) + 2.0
                        };
                        let bend = if happy {
                            -14.0
                        } else {
                            14.0 + model.breath * 2.0
                        };
                        quad_curve(e.ex - e.w * 0.36, yy, e.ex, yy + bend, e.ex + e.w * 0.36, yy, 14)
                    };
                    draw_ribbon_face(&tf, &pts, 20.0, glow_d, 0.16 * closed * bright, draw)?;
                    draw_ribbon_face(&tf, &pts, 14.0, glow_d, 0.24 * closed * bright, draw)?;
                    draw_stroke_face(&tf, &pts, 8.0, eye_d, 0.92 * closed, draw)?;
                }
            }

            // Gritted teeth while straining
            let g = clamp((effort - 0.35) / 0.3, 0.0, 1.0);
            if g > 0.01 {
                let mx = (model.spring(SpringId::GxL).v + model.spring(SpringId::GxR).v) * 7.0
                    + f64::from(model.effort_side) * effort * 4.0;
                let my = above_wheel(mx, 62.0 + (clock * 45.0).sin() * 0.8 * effort, 6.0);
                let hw = 14.0 + effort * 4.0;
                let zig: Vec<(f64, f64)> = (0..7)
                    .map(|i| {
                        (
                            mx + hw * ((i as f64) / 3.0 - 1.0),
                            my + (if i % 2 == 1 { 3.5 } else { -3.5 }) * (0.6 + effort * 0.4),
                        )
                    })
                    .collect();
                draw_stroke_face(&tf, &zig, 4.0, eye_d, 0.9 * g, draw)?;
            }

            // Open mouth
            let o = clamp(model.spring(SpringId::MO).v, 0.0, 1.0) * (1.0 - g);
            if o > 0.12 {
                let mx = (model.spring(SpringId::GxL).v + model.spring(SpringId::GxR).v) * 7.0;
                let my = above_wheel(
                    mx,
                    64.0 + (model.spring(SpringId::GyL).v + model.spring(SpringId::GyR).v) * 4.0,
                    5.0 + o * 10.0,
                );
                draw_ellipse_face(&tf, mx, my + 2.0, 6.0 + o * 6.0, 3.0 + o * 10.0, rgba(eye_d, o), draw)?;
                draw_ellipse_face(
                    &tf,
                    mx,
                    my + 3.0,
                    3.0 + o * 3.6,
                    1.5 + o * 6.5,
                    ui_paint::color(24, 10, 4, (255.0 * o * 0.85) as u8),
                    draw,
                )?;
            }

            draw_props(&tf, model, eye_d, glow_d, glow_id, eye_edge, &above_wheel, draw)?;
            draw_particles(&tf, model, eye_d, draw)?;
        }

        if let Some(sp) = speed {
            draw_speed(sp, eye_d, rect, glow_id, draw)?;
        }
        Ok(())
    })();

    if let Some(renderer) = draw.native_renderer() {
        renderer.flush();
        renderer.culling(true);
    }
    result
}
