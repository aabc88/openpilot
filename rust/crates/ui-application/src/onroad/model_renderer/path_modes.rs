use super::{
    drawing::{self, PathPaint},
    math::float,
    ModelRenderer,
};
use crate::Error;
use openpilot_ui_framework::{draw::Draw, geometry::Point};
impl ModelRenderer {
    pub(super) fn draw_complex(&self, draw: &mut dyn Draw, paint: PathPaint) -> Result<(), Error> {
        let points = &self.common.path.projected;
        let length = points.len();
        if length < 6 {
            return Ok(());
        }
        for i in (0..length / 2 - 1).step_by(3) {
            let e = length - i - 1;
            let quad = [
                points[i],
                points[i + 1],
                midpoint(points[i + 2], points[e - 2]),
                points[e - 1],
                points[e],
                midpoint(points[i + 1], points[e - 1]),
            ];
            drawing::two_quads(draw, &quad, paint)?;
        }
        Ok(())
    }
}
pub(super) fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: float((f64::from(a.x) + f64::from(b.x)) / 2.),
        y: float((f64::from(a.y) + f64::from(b.y)) / 2.),
    }
}
