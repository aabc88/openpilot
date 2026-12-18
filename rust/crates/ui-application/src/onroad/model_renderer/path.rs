use super::{
    colors,
    drawing::PathPaint,
    input::Input,
    math::{clip, integer},
    path_sampling, ModelRenderer,
};
use crate::{
    onroad::path_geometry::{self, PathRibbon},
    Error,
};
use openpilot_ui_framework::draw::Draw;

pub(super) fn fixed_path_color(long_active: bool) -> i32 {
    // Keep the previous defaults: outlined yellow (12) when active, orange (1) otherwise.
    if long_active {
        12
    } else {
        1
    }
}

impl ModelRenderer {
    fn make_path(&mut self, input: &Input<'_>) -> Result<bool, Error> {
        if !input.valid("modelV2")? || !input.valid("carState")? {
            return Ok(false);
        }
        let line = &self.common.path.raw;
        if line.is_empty() {
            return Ok(false);
        }
        let maximum = clip(f64::from(line[line.len() - 1].0[0]), 10., 100.) - 2.;
        self.carrot.long_active = input.selfdrive.get_enabled();
        self.carrot.mode = 9;
        self.carrot.color = fixed_path_color(self.carrot.long_active);
        let distances = path_sampling::animated_distances(
            &mut self.carrot,
            f64::from(input.car.get_v_ego_cluster()),
            maximum,
            self.clock.frames,
        );
        let samples = path_geometry::sample_path(line, &distances)?;
        // Animated path order intentionally permits inversions, matching model_renderer.py.
        self.common.path.projected = path_geometry::project_path(
            &self.common.projection,
            &samples,
            PathRibbon {
                width: self.carrot.width,
                height: [1.22, 1.22],
                allow_invert: true,
            },
        )?;
        Ok(!self.common.path.projected.is_empty())
    }
    pub(super) fn draw_path(
        &mut self,
        input: &Input<'_>,
        now: f64,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        self.settings.refresh(self.context.params.as_ref(), now)?;
        if !self.make_path(input)? {
            return Ok(());
        }
        self.update_path_end(input)?;
        self.carrot.lane_speed = integer(f64::from(input.car.get_use_lane_line_speed()))?;
        let brake = input.car.get_brake_lights();
        let color = fixed_path_color(self.carrot.long_active);
        let paint = PathPaint {
            fill: colors::path(color)?,
            brake,
            color_index: color,
        };
        self.draw_complex(draw, paint)?;
        self.draw_path_end(draw)?;
        self.draw_tires(input, now, draw)
    }
}
