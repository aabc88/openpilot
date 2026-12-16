//! Drawing primitives and 13 facial expressions for [`super::MochiScreensaver`].
use super::Expression;
use crate::paint::color;
use num_traits::ToPrimitive;
use openpilot_ui_framework::{
    draw::{Draw, Ring},
    geometry::{Point, Rect},
    text_layout::float,
    Error,
};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

pub(crate) const BLACK: u32 = color(0, 0, 0, 255);
pub(crate) const WHITE: u32 = color(255, 255, 255, 255);
pub(crate) const INK: u32 = color(20, 22, 26, 255);
pub(crate) const YELLOW: u32 = color(255, 210, 63, 255);
pub(crate) const AMBER: u32 = color(255, 176, 32, 255);
pub(crate) const SWEAT_BLUE: u32 = color(127, 212, 255, 255);
pub(crate) const ZZZ_BLUE: u32 = color(159, 216, 255, 255);
pub(crate) const TONGUE_PINK: u32 = color(255, 159, 176, 255);
pub(crate) const ENGAGE_GREEN: u32 = color(43, 217, 138, 255);
pub(crate) const RED_LIGHT: u32 = color(255, 82, 82, 255);
pub(crate) const TL_BODY: u32 = color(34, 36, 42, 255);
pub(crate) const TL_DIM_Y: u32 = color(255, 201, 63, 72);
pub(crate) const TL_DIM_G: u32 = color(43, 217, 138, 72);
pub(crate) const PRESS_TRACK: u32 = color(255, 255, 255, 60);

const VIEWBOX_W: f64 = 400.0;
const VIEWBOX_H: f64 = 240.0;
const ELLIPSE_SLICES: usize = 18;
const QUAD_STEPS: usize = 12;

fn with_alpha(base: u32, alpha: u8) -> u32 {
    let [r, g, b, _] = base.to_le_bytes();
    color(r, g, b, alpha)
}

fn alpha_u8(value: f64) -> u8 {
    value.trunc().clamp(0.0, 255.0).to_u8().unwrap_or(0)
}

fn trunc_i32(value: f64) -> i32 {
    value.trunc().to_i32().unwrap_or(0)
}

fn pt(ox: f64, oy: f64, s: f64, x: f64, y: f64) -> Point {
    Point {
        x: float(ox + x * s),
        y: float(oy + y * s),
    }
}

/// Whole-face `(dx, dy, scale)` animation offsets in virtual 400x240 units.
pub(crate) fn motion_for(state: Expression, t: f64) -> (f64, f64, f64) {
    match state {
        Expression::Decel => (
            (t * 20.0).sin() * 11.0 + (t * 33.0).sin() * 4.0,
            (t * 20.0 + 1.0).sin() * 3.0,
            1.0 + 0.05 * (t * 6.0).sin(),
        ),
        Expression::Emergency => (
            (t * 45.0).sin() * 4.5 + (t * 29.0).sin() * 3.0,
            (t * 39.0).cos() * 4.0,
            1.0 + 0.02 * (t * 45.0).sin(),
        ),
        Expression::Accel => (
            (t * 5.2).sin() * 3.0,
            -(t * 5.2).sin().abs() * 17.0,
            1.0 + 0.05 * (t * 5.2).sin().abs(),
        ),
        Expression::LaneRight => (17.0 * (t * 2.1).sin(), 3.0 * (t * 4.2).sin(), 1.0),
        Expression::LaneLeft => (-17.0 * (t * 2.1).sin(), 3.0 * (t * 4.2).sin(), 1.0),
        Expression::BlinkRight | Expression::BlinkLeft => {
            (0.0, -(t * 3.4).sin().abs() * 13.0, 1.0)
        }
        Expression::Start => (
            0.0,
            -(t * 4.4).sin().abs() * 21.0,
            1.0 + 0.06 * (t * 4.4).sin().abs(),
        ),
        Expression::Engage => (0.0, 2.5 * (t * 2.6).sin(), 1.0 + 0.045 * (t * 2.6).sin()),
        Expression::Disengage => (
            4.0 * (t * 0.6).sin(),
            5.0 + 4.0 * (t * 0.9 + 1.0).sin(),
            1.0,
        ),
        Expression::Driving => (3.0 * (t * 1.1).sin(), 5.5 * (t * 1.8).sin(), 1.0),
        Expression::Reverse => (10.0 + 8.0 * (t * 1.7).sin(), 3.0 * (t * 2.3).sin(), 1.0),
        Expression::Waiting => (5.0 * (t * 0.8).sin(), 4.0 * (t * 1.5 + 0.7).sin(), 1.0),
    }
}

/// Renders the circular long-press hold progress indicator at `pos`.
pub(crate) fn draw_press_progress(
    draw: &mut dyn Draw,
    rect: Rect,
    pos: Point,
    progress: f64,
) -> Result<(), Error> {
    let radius = 70.0 * (f64::from(rect.width) / 2160.0).min(f64::from(rect.height) / 1080.0);
    let inner = radius * 0.87;
    draw.ring(Ring {
        center: pos,
        inner: float(inner),
        outer: float(radius),
        start: 0.0,
        end: 360.0,
        segments: 48,
        color: PRESS_TRACK,
    })?;
    if progress > 0.0 {
        draw.ring(Ring {
            center: pos,
            inner: float(inner),
            outer: float(radius),
            start: -90.0,
            end: float(-90.0 + 360.0 * progress),
            segments: 48,
            color: ENGAGE_GREEN,
        })?;
    }
    Ok(())
}

/// Renders the black backdrop and the animated 400x240 face centered in `rect`.
pub(crate) fn draw_screensaver(
    draw: &mut dyn Draw,
    rect: Rect,
    state: Expression,
    now: f64,
) -> Result<(), Error> {
    draw.rounded(rect, 0.0, BLACK)?;
    let (mx, my, ms) = motion_for(state, now);
    let base_scale =
        (f64::from(rect.width) / VIEWBOX_W).min(f64::from(rect.height) / VIEWBOX_H);
    let scale = base_scale * ms;
    let ox = f64::from(rect.x) + (f64::from(rect.width) - VIEWBOX_W * scale) / 2.0
        + mx * base_scale;
    let oy = f64::from(rect.y) + (f64::from(rect.height) - VIEWBOX_H * scale) / 2.0
        + my * base_scale;
    draw_face(draw, ox, oy, scale, state, now)
}

fn draw_triangle(draw: &mut dyn Draw, a: Point, b: Point, c: Point, tint: u32) -> Result<(), Error> {
    draw.triangle_strip(&[a, b, c], tint)
}

/// Draws a filled ellipse using a single counter-clockwise triangle strip
/// (`2 * ELLIPSE_SLICES` = 36 perimeter segments, matching raylib `DrawEllipse`).
fn draw_ellipse(
    draw: &mut dyn Draw,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    tint: u32,
) -> Result<(), Error> {
    if rx <= 0.0 || ry <= 0.0 {
        return Ok(());
    }
    let cx = cx.trunc();
    let cy = cy.trunc();
    let mut strip = Vec::with_capacity(ELLIPSE_SLICES * 2);
    strip.push(Point {
        x: float(cx - rx),
        y: float(cy),
    });
    for k in 1..ELLIPSE_SLICES {
        let theta = (k as f64) * PI / (ELLIPSE_SLICES as f64);
        let x = cx - rx * theta.cos();
        let dy = ry * theta.sin();
        strip.push(Point {
            x: float(x),
            y: float(cy + dy),
        });
        strip.push(Point {
            x: float(x),
            y: float(cy - dy),
        });
    }
    strip.push(Point {
        x: float(cx + rx),
        y: float(cy),
    });
    draw.triangle_strip(&strip, tint)
}

fn draw_quad(
    draw: &mut dyn Draw,
    (ox, oy, s): (f64, f64, f64),
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    thick: f64,
    tint: u32,
) -> Result<(), Error> {
    let mut prev: Option<Point> = None;
    for i in 0..=QUAD_STEPS {
        let t = (i as f64) / (QUAD_STEPS as f64);
        let u = 1.0 - t;
        let x = u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0;
        let y = u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1;
        let current = pt(ox, oy, s, x, y);
        if let Some(start) = prev {
            draw.line(start, current, float(thick * s), tint)?;
        }
        prev = Some(current);
    }
    draw.circle(pt(ox, oy, s, p0.0, p0.1), float(thick * 0.5 * s), tint)?;
    draw.circle(pt(ox, oy, s, p2.0, p2.1), float(thick * 0.5 * s), tint)
}

fn draw_open_eye(
    draw: &mut dyn Draw,
    (ox, oy, s): (f64, f64, f64),
    cx: f64,
    pdx: f64,
    pdy: f64,
    blink: bool,
) -> Result<(), Error> {
    if blink {
        return draw.line(
            pt(ox, oy, s, cx - 34.0, 96.0),
            pt(ox, oy, s, cx + 34.0, 96.0),
            float(10.0 * s),
            WHITE,
        );
    }
    draw_ellipse(draw, ox + cx * s, oy + 96.0 * s, 38.0 * s, 46.0 * s, WHITE)?;
    draw.circle(pt(ox, oy, s, cx + pdx, 96.0 + pdy), float(15.0 * s), INK)?;
    draw.circle(
        pt(ox, oy, s, cx + pdx + 5.5, 90.0 + pdy),
        float(5.0 * s),
        WHITE,
    )
}

fn draw_sparkle(
    draw: &mut dyn Draw,
    (ox, oy, s): (f64, f64, f64),
    x: f64,
    y: f64,
    sz: f64,
    alpha: u8,
) -> Result<(), Error> {
    let tint = with_alpha(YELLOW, alpha);
    let h = sz * 0.28;
    draw_triangle(
        draw,
        pt(ox, oy, s, x, y - sz),
        pt(ox, oy, s, x - h, y),
        pt(ox, oy, s, x + h, y),
        tint,
    )?;
    draw_triangle(
        draw,
        pt(ox, oy, s, x, y + sz),
        pt(ox, oy, s, x + h, y),
        pt(ox, oy, s, x - h, y),
        tint,
    )?;
    draw_triangle(
        draw,
        pt(ox, oy, s, x - sz, y),
        pt(ox, oy, s, x, y + h),
        pt(ox, oy, s, x, y - h),
        tint,
    )?;
    draw_triangle(
        draw,
        pt(ox, oy, s, x + sz, y),
        pt(ox, oy, s, x, y - h),
        pt(ox, oy, s, x, y + h),
        tint,
    )
}

fn draw_star(
    draw: &mut dyn Draw,
    (ox, oy, s): (f64, f64, f64),
    cx: f64,
    cy: f64,
    ro: f64,
    ri: f64,
    tint: u32,
) -> Result<(), Error> {
    let center = pt(ox, oy, s, cx, cy);
    let pts: [Point; 10] = std::array::from_fn(|i| {
        let r = if i % 2 == 0 { ro } else { ri };
        let a = -FRAC_PI_2 + (i as f64) * PI / 5.0;
        pt(ox, oy, s, cx + r * a.cos(), cy + r * a.sin())
    });
    for i in 0..10 {
        draw_triangle(draw, center, pts[(i + 1) % 10], pts[i], tint)?;
    }
    Ok(())
}

/// Renders one of the 13 Mochi facial expressions in virtual 400x240 space.
pub(crate) fn draw_face(
    draw: &mut dyn Draw,
    ox: f64,
    oy: f64,
    s: f64,
    state: Expression,
    now: f64,
) -> Result<(), Error> {
    let tf = (ox, oy, s);
    let blink_cycle = now.rem_euclid(3.4);
    let is_blink = blink_cycle > 3.25 && blink_cycle < 3.38;
    let sway = (now * 2.0).sin() * 2.0;

    match state {
        Expression::Decel => {
            let shake = (now * 26.0).sin() * 2.0;
            for cx in [138.0, 262.0] {
                draw_ellipse(
                    draw,
                    ox + (cx + shake) * s,
                    oy + 94.0 * s,
                    42.0 * s,
                    52.0 * s,
                    WHITE,
                )?;
                draw.circle(pt(ox, oy, s, cx + shake, 84.0), float(16.0 * s), INK)?;
                draw.circle(
                    pt(ox, oy, s, cx + shake + 6.0, 78.0),
                    float(5.5 * s),
                    WHITE,
                )?;
            }
            draw.line(
                pt(ox, oy, s, 96.0, 34.0),
                pt(ox, oy, s, 86.0, 18.0),
                float(6.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 304.0, 34.0),
                pt(ox, oy, s, 314.0, 18.0),
                float(6.0 * s),
                WHITE,
            )?;
            draw.circle_lines(
                (trunc_i32(ox + 200.0 * s), trunc_i32(oy + 178.0 * s)),
                float(10.0 * s),
                WHITE,
            )?;
        }

        Expression::Emergency => {
            for (idx, sx) in [(0, 58.0), (1, 342.0)] {
                let ph = (now + f64::from(idx) * 0.5).rem_euclid(1.0);
                let drop_y = 52.0 - 10.0 + 56.0 * ph;
                let factor = if ph < 0.22 {
                    ph / 0.22
                } else if ph > 0.78 {
                    (1.0 - ph) / 0.22
                } else {
                    1.0
                };
                let tint = with_alpha(SWEAT_BLUE, alpha_u8(255.0 * factor));
                draw.circle(pt(ox, oy, s, sx, drop_y + 7.0), float(10.0 * s), tint)?;
                draw_triangle(
                    draw,
                    pt(ox, oy, s, sx, drop_y - 14.0),
                    pt(ox, oy, s, sx - 9.0, drop_y + 5.0),
                    pt(ox, oy, s, sx + 9.0, drop_y + 5.0),
                    tint,
                )?;
            }
            let tremble_x = (now * 45.0).sin() * 3.5 + (now * 29.0).sin() * 2.5;
            let tremble_y = (now * 39.0).cos() * 3.0;
            // > < eyes
            draw.line(
                pt(ox, oy, s, 170.0, 62.0),
                pt(ox, oy, s, 110.0, 96.0),
                float(13.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 110.0, 96.0),
                pt(ox, oy, s, 170.0, 130.0),
                float(13.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 230.0, 62.0),
                pt(ox, oy, s, 290.0, 96.0),
                float(13.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 290.0, 96.0),
                pt(ox, oy, s, 230.0, 130.0),
                float(13.0 * s),
                WHITE,
            )?;
            // Wavy trembling mouth
            let mut prev: Option<Point> = None;
            for i in 0..17_u32 {
                let x = 168.0 + f64::from(i) * 4.0 + tremble_x;
                let y = 178.0 + (f64::from(i) * 1.6).sin() * 6.0 + tremble_y;
                let current = pt(ox, oy, s, x, y);
                if let Some(start) = prev {
                    draw.line(start, current, float(7.0 * s), WHITE)?;
                }
                prev = Some(current);
            }
        }

        Expression::Accel => {
            for (i, y) in [(0, 58.0), (1, 96.0), (2, 134.0)] {
                let ph = (now / 0.6 + f64::from(i) * 0.33).rem_euclid(1.0);
                let dx = 24.0 - 60.0 * ph;
                let factor = if ph < 0.3 { ph / 0.3 } else { (1.0 - ph) / 0.7 };
                draw.line(
                    pt(ox, oy, s, 18.0 + dx, y),
                    pt(ox, oy, s, 58.0 + dx, y),
                    float(6.0 * s),
                    with_alpha(WHITE, alpha_u8(240.0 * factor)),
                )?;
            }
            let star_scale = 1.16 + 0.16 * (now * TAU / 0.9).sin();
            draw_star(
                draw,
                tf,
                138.0,
                96.0,
                47.0 * star_scale,
                21.0 * star_scale,
                YELLOW,
            )?;
            draw_star(
                draw,
                tf,
                262.0,
                96.0,
                47.0 * star_scale,
                21.0 * star_scale,
                YELLOW,
            )?;
            draw_quad(draw, tf, (177.0, 161.0), (200.0, 184.0), (223.0, 161.0), 7.0, WHITE)?;
            let sin_p = (now * 5.2).sin();
            let cos_p = (now * 5.2).cos();
            draw_sparkle(
                draw,
                tf,
                330.0,
                150.0,
                11.0 * (0.95 + 0.45 * sin_p),
                alpha_u8(170.0 + 85.0 * sin_p),
            )?;
            draw_sparkle(
                draw,
                tf,
                66.0,
                168.0,
                9.0 * (0.95 + 0.45 * cos_p),
                alpha_u8(170.0 + 85.0 * cos_p),
            )?;
        }

        Expression::LaneRight => {
            draw_open_eye(draw, tf, 138.0, 12.0, 0.0, is_blink)?;
            draw_open_eye(draw, tf, 262.0, 12.0, 0.0, is_blink)?;
            draw_quad(draw, tf, (179.0, 165.0), (200.0, 183.0), (221.0, 165.0), 7.0, WHITE)?;
            let sx = (now * 5.0).sin() * 6.0;
            draw.line(
                pt(ox, oy, s, 330.0 + sx, 74.0),
                pt(ox, oy, s, 352.0 + sx, 96.0),
                float(8.0 * s),
                AMBER,
            )?;
            draw.line(
                pt(ox, oy, s, 352.0 + sx, 96.0),
                pt(ox, oy, s, 330.0 + sx, 118.0),
                float(8.0 * s),
                AMBER,
            )?;
        }

        Expression::LaneLeft => {
            draw_open_eye(draw, tf, 138.0, -12.0, 0.0, is_blink)?;
            draw_open_eye(draw, tf, 262.0, -12.0, 0.0, is_blink)?;
            draw_quad(draw, tf, (179.0, 165.0), (200.0, 183.0), (221.0, 165.0), 7.0, WHITE)?;
            let sx = (now * 5.0).sin() * 6.0;
            draw.line(
                pt(ox, oy, s, 70.0 - sx, 74.0),
                pt(ox, oy, s, 48.0 - sx, 96.0),
                float(8.0 * s),
                AMBER,
            )?;
            draw.line(
                pt(ox, oy, s, 48.0 - sx, 96.0),
                pt(ox, oy, s, 70.0 - sx, 118.0),
                float(8.0 * s),
                AMBER,
            )?;
        }

        Expression::BlinkRight => {
            if trunc_i32(now * 2.5).rem_euclid(2) == 0 {
                draw.circle(pt(ox, oy, s, 356.0, 42.0), float(13.0 * s), AMBER)?;
            }
            draw_open_eye(draw, tf, 138.0, 0.0, 0.0, is_blink)?;
            draw_quad(draw, tf, (230.0, 90.0), (262.0, 118.0), (294.0, 90.0), 11.0, WHITE)?;
            draw_quad(draw, tf, (181.0, 164.0), (200.0, 182.0), (219.0, 164.0), 7.0, WHITE)?;
        }

        Expression::BlinkLeft => {
            if trunc_i32(now * 2.5).rem_euclid(2) == 0 {
                draw.circle(pt(ox, oy, s, 44.0, 42.0), float(13.0 * s), AMBER)?;
            }
            draw_quad(draw, tf, (106.0, 90.0), (138.0, 118.0), (170.0, 90.0), 11.0, WHITE)?;
            draw_open_eye(draw, tf, 262.0, 0.0, 0.0, is_blink)?;
            draw_quad(draw, tf, (181.0, 164.0), (200.0, 182.0), (219.0, 164.0), 7.0, WHITE)?;
        }

        Expression::Start => {
            let b = (now * 3.0).sin() * 3.0;
            draw_sparkle(
                draw,
                tf,
                58.0,
                52.0,
                12.0,
                alpha_u8(170.0 + 85.0 * (now * 3.5).sin()),
            )?;
            draw_sparkle(
                draw,
                tf,
                342.0,
                52.0,
                12.0,
                alpha_u8(170.0 + 85.0 * (now * 3.0).cos()),
            )?;
            draw_sparkle(
                draw,
                tf,
                356.0,
                150.0,
                9.0,
                alpha_u8(170.0 + 85.0 * (now * 4.0).sin()),
            )?;
            draw_quad(
                draw,
                tf,
                (100.0, 108.0 + b),
                (138.0, 56.0 + b),
                (176.0, 108.0 + b),
                12.0,
                WHITE,
            )?;
            draw_quad(
                draw,
                tf,
                (224.0, 108.0 + b),
                (262.0, 56.0 + b),
                (300.0, 108.0 + b),
                12.0,
                WHITE,
            )?;
            draw_quad(
                draw,
                tf,
                (173.0, 156.0 + b),
                (200.0, 196.0 + b),
                (227.0, 156.0 + b),
                7.0,
                WHITE,
            )?;
            draw_ellipse(
                draw,
                ox + 200.0 * s,
                oy + (179.0 + b) * s,
                12.0 * s,
                6.0 * s,
                TONGUE_PINK,
            )?;
        }

        Expression::Engage => {
            draw.circle(pt(ox, oy, s, 200.0, 30.0), float(6.0 * s), ENGAGE_GREEN)?;
            for cx in [138.0, 262.0] {
                draw.line(
                    pt(ox, oy, s, cx - 38.0, 52.0),
                    pt(ox, oy, s, cx + 38.0, 52.0),
                    float(10.0 * s),
                    WHITE,
                )?;
                draw_ellipse(draw, ox + cx * s, oy + 98.0 * s, 36.0 * s, 30.0 * s, WHITE)?;
                draw.circle(pt(ox, oy, s, cx, 99.0), float(13.0 * s), INK)?;
                draw.circle(pt(ox, oy, s, cx + 4.5, 94.0), float(4.5 * s), WHITE)?;
            }
            draw.line(
                pt(ox, oy, s, 185.0, 174.0),
                pt(ox, oy, s, 215.0, 174.0),
                float(7.0 * s),
                WHITE,
            )?;
        }

        Expression::Disengage => {
            draw_quad(
                draw,
                tf,
                (102.0, 88.0 + sway),
                (138.0, 118.0 + sway),
                (174.0, 88.0 + sway),
                11.0,
                WHITE,
            )?;
            draw_quad(
                draw,
                tf,
                (226.0, 88.0 + sway),
                (262.0, 118.0 + sway),
                (298.0, 88.0 + sway),
                11.0,
                WHITE,
            )?;
            let yawn_ry = 11.0 * (0.95 + 0.40 * (now * PI).sin());
            draw_ellipse(
                draw,
                ox + 200.0 * s,
                oy + (176.0 + sway) * s,
                9.0 * s,
                yawn_ry * s,
                WHITE,
            )?;
            for (idx, (zx, zy, zsz)) in [
                (0, (308.0, 74.0, 24.0)),
                (1, (330.0, 52.0, 32.0)),
                (2, (356.0, 28.0, 40.0)),
            ] {
                let ph = (now * 0.42 + f64::from(idx) / 3.0).rem_euclid(1.0);
                let factor = if ph < 0.18 {
                    ph / 0.18
                } else if ph > 0.72 {
                    (1.0 - ph) / 0.28
                } else {
                    1.0
                };
                let z_scale = 0.6 + 0.75 * ph;
                draw.default_text(
                    "Z",
                    (
                        trunc_i32(ox + (zx + 26.0 * ph) * s),
                        trunc_i32(oy + (zy + 10.0 - 58.0 * ph - zsz * 0.5) * s),
                    ),
                    trunc_i32(zsz * z_scale * s),
                    with_alpha(ZZZ_BLUE, alpha_u8(255.0 * factor)),
                )?;
            }
        }

        Expression::Reverse => {
            draw.circle(pt(ox, oy, s, 350.0, 42.0), float(16.0 * s), AMBER)?;
            draw.default_text(
                "R",
                (trunc_i32(ox + 344.0 * s), trunc_i32(oy + 33.0 * s)),
                trunc_i32(18.0 * s),
                INK,
            )?;
            draw.line(
                pt(ox, oy, s, 102.0, 44.0),
                pt(ox, oy, s, 174.0, 36.0),
                float(8.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 226.0, 36.0),
                pt(ox, oy, s, 298.0, 44.0),
                float(8.0 * s),
                WHITE,
            )?;
            let peek_dx = 12.0 + 8.0 * (now * 3.3).sin();
            draw_open_eye(draw, tf, 138.0, peek_dx, -1.0, is_blink)?;
            draw_open_eye(draw, tf, 262.0, peek_dx, -1.0, is_blink)?;
            draw.circle_lines(
                (trunc_i32(ox + 200.0 * s), trunc_i32(oy + 178.0 * s)),
                float(7.0 * s),
                WHITE,
            )?;
        }

        Expression::Waiting => {
            draw.rounded_segments(
                Rect {
                    x: float(ox + 342.0 * s),
                    y: float(oy + 15.0 * s),
                    width: float(28.0 * s),
                    height: float(80.0 * s),
                },
                0.4,
                8,
                TL_BODY,
                false,
            )?;
            draw.circle(
                pt(ox, oy, s, 356.0, 30.0),
                float((8.5 + 1.5 * (now * 7.8).sin()) * s),
                RED_LIGHT,
            )?;
            draw.circle(pt(ox, oy, s, 356.0, 55.0), float(8.5 * s), TL_DIM_Y)?;
            draw.circle(pt(ox, oy, s, 356.0, 80.0), float(8.5 * s), TL_DIM_G)?;
            draw.line(
                pt(ox, oy, s, 173.0, 44.0),
                pt(ox, oy, s, 103.0, 56.0),
                float(9.0 * s),
                WHITE,
            )?;
            draw.line(
                pt(ox, oy, s, 227.0, 44.0),
                pt(ox, oy, s, 297.0, 56.0),
                float(9.0 * s),
                WHITE,
            )?;
            let roll_x = (now * 2.2).sin() * 10.0;
            let roll_y = -6.0 - 6.0 * (now * 2.2).cos().abs();
            draw_open_eye(draw, tf, 138.0, roll_x, roll_y, is_blink)?;
            draw_open_eye(draw, tf, 262.0, roll_x, roll_y, is_blink)?;
            draw_quad(draw, tf, (185.0, 177.0), (200.0, 171.0), (215.0, 177.0), 7.0, WHITE)?;
        }

        Expression::Driving => {
            draw_quad(
                draw,
                tf,
                (103.0, 46.0 + sway),
                (138.0, 35.0 + sway),
                (173.0, 46.0 + sway),
                7.0,
                WHITE,
            )?;
            draw_quad(
                draw,
                tf,
                (227.0, 46.0 + sway),
                (262.0, 35.0 + sway),
                (297.0, 46.0 + sway),
                7.0,
                WHITE,
            )?;
            draw_open_eye(draw, tf, 138.0, 0.0, 1.0, is_blink)?;
            draw_open_eye(draw, tf, 262.0, 0.0, 1.0, is_blink)?;
            draw_quad(
                draw,
                tf,
                (181.0, 166.0 + sway),
                (200.0, 182.0 + sway),
                (219.0, 166.0 + sway),
                7.0,
                WHITE,
            )?;
        }
    }

    Ok(())
}
