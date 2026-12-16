use super::{Filters, ModelRenderer};
use crate::{
    display_clock::DisplayClock,
    onroad::model_renderer::{
        colors,
        common::ModelPoints,
        input::Input,
        math::{byte, clip},
    },
    paint::color,
    state::Status,
    Error,
};
use openpilot_ui_framework::{
    draw::Draw,
    geometry::Rect,
    polygon::{self, Fill, Gradient},
};

/// Disengaged but steering (AlwaysLateral): the same fading path in grey, so
/// it reads as "steering only".
pub const LATERAL_ONLY_COLORS: [u32; 3] = [
    color(170, 170, 170, 115),
    color(150, 150, 150, 95),
    color(150, 150, 150, 0),
];

/// Not engaged, but openpilot is steering (AlwaysLateral): draw the path grey
/// instead of hiding it.
pub fn lateral_only_path(status: Status, lat_active: bool) -> bool {
    status == Status::Disengaged && lat_active
}

pub(super) fn draw_lane_lines(
    lanes: &[ModelPoints; 4],
    roads: &[ModelPoints; 2],
    probabilities: &[f32],
    deviations: &[f32],
    rect: Rect,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    // C4 keeps a neutral, continuous outline; Navdy still uses lane types.
    for (i, lane) in lanes.iter().enumerate() {
        if lane.projected.is_empty() {
            continue;
        }
        let probability = probabilities
            .get(i)
            .copied()
            .ok_or(Error::Contract("missing lane probability"))?;
        let alpha = byte(clip(f64::from(probability), 0., 0.7) * 255.)?;
        polygon::polygon(
            draw,
            &lane.projected,
            (rect, Fill::Color(color(255, 255, 255, alpha))),
        )?;
    }
    for (i, road) in roads.iter().enumerate() {
        if road.projected.is_empty() {
            continue;
        }
        let deviation = deviations
            .get(i)
            .copied()
            .ok_or(Error::Contract("missing road deviation"))?;
        let alpha = byte(clip(1. - f64::from(deviation), 0., 0.7) * 255.)?;
        polygon::polygon(
            draw,
            &road.projected,
            (rect, Fill::Color(color(255, 255, 255, alpha))),
        )?;
    }
    Ok(())
}

pub(super) struct PathDraw<'a> {
    pub projected: &'a [openpilot_ui_framework::geometry::Point],
    pub rect: Rect,
    pub longitudinal: bool,
    pub experimental: bool,
    pub allow_throttle: bool,
    pub status: Status,
    pub lat_active: bool,
    pub clock: &'a DisplayClock,
    pub filters: &'a mut Filters,
    pub gradient: &'a Gradient,
}

pub(super) fn draw_path_polygon(state: PathDraw<'_>, draw: &mut dyn Draw) -> Result<(), Error> {
    if state.projected.is_empty() {
        return Ok(());
    }
    let throttle = state.allow_throttle || !state.longitudinal;
    let alpha = 1. - state.clock.retention(1. - 0.05 / (0.25 + 0.05));
    state.filters.throttle =
        (1. - alpha) * state.filters.throttle + alpha * f64::from(u8::from(throttle));

    if lateral_only_path(state.status, state.lat_active) {
        let gradient = Gradient::new(
            (0., 1.),
            (0., 0.),
            LATERAL_ONLY_COLORS.to_vec(),
            vec![0., 0.5, 1.],
        );
        polygon::polygon(
            draw,
            state.projected,
            (state.rect, Fill::Gradient(&gradient)),
        )?;
        return Ok(());
    }

    if state.experimental {
        let fill = if state.status == Status::Disengaged {
            Fill::Color(color(0, 0, 0, 90))
        } else if state.gradient.colors.len() > 1 {
            Fill::Gradient(state.gradient)
        } else {
            Fill::Color(color(255, 255, 255, 30))
        };
        polygon::polygon(draw, state.projected, (state.rect, fill))?;
    } else if state.status == Status::Disengaged {
        polygon::polygon(
            draw,
            state.projected,
            (state.rect, Fill::Color(color(0, 0, 0, 90))),
        )?;
    } else {
        let factor = (state.filters.throttle * 100.).round_ties_even() / 100.;
        let colors = colors::COAST
            .into_iter()
            .zip(colors::THROTTLE)
            .map(|(a, b)| colors::blend(a, b, factor))
            .collect::<Result<_, _>>()?;
        let gradient = Gradient::new((0., 1.), (0., 0.), colors, vec![0., 0.5, 1.]);
        polygon::polygon(
            draw,
            state.projected,
            (state.rect, Fill::Gradient(&gradient)),
        )?;
    }
    Ok(())
}

impl ModelRenderer {
    pub(super) fn draw_lanes(&self, draw: &mut dyn Draw) -> Result<(), Error> {
        draw_lane_lines(
            &self.common.lanes,
            &self.common.roads,
            &self.common.probabilities,
            &self.common.deviations,
            self.widget.rect,
            draw,
        )
    }

    pub(super) fn draw_path(
        &mut self,
        input: &Input<'_>,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let (status, lat_active) = {
            let ui = self.context.ui.borrow();
            (ui.status, ui.lat_active)
        };
        draw_path_polygon(
            PathDraw {
                projected: &self.common.path.projected,
                rect: self.widget.rect,
                longitudinal: self.common.longitudinal,
                experimental: self.common.experimental,
                allow_throttle: input.longitudinal.get_allow_throttle(),
                status,
                lat_active,
                clock: &self.clock,
                filters: &mut self.filters,
                gradient: &self.gradient,
            },
            draw,
        )
    }
}
