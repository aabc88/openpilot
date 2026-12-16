use super::{Filters, ModelRenderer};
use crate::{
    display_clock::DisplayClock,
    onroad::model_renderer::{
        common::ModelPoints,
        input::Input,
        math::{clip, float, index},
        projection::{Projection, Ribbon},
    },
    Error,
};

pub(super) struct GeometryState<'a> {
    pub path: &'a mut ModelPoints,
    pub lanes: &'a mut [ModelPoints; 4],
    pub roads: &'a mut [ModelPoints; 2],
    pub probabilities: &'a [f32],
    pub acceleration: &'a [f32],
    pub projection: &'a Projection,
    pub path_height: f64,
    pub clock: &'a DisplayClock,
    pub filters: &'a mut Filters,
}

pub(super) fn update_geometry(
    state: GeometryState<'_>,
    lead_d_rel: Option<f64>,
) -> Result<(), Error> {
    let mut maximum = clip(
        f64::from(state.path.raw[state.path.raw.len() - 1].0[0]),
        10.,
        100.,
    );
    let end = index(&state.lanes[0].raw, maximum);

    for i in 0..4 {
        let factor = if i == 0 { 0.12_f32 } else { 0.16 };
        let probability = state
            .probabilities
            .get(i)
            .copied()
            .ok_or(Error::Contract("missing lane probability"))?;
        state.lanes[i].projected = state.projection.ribbon(
            &state.lanes[i].raw,
            Ribbon {
                half_width: f64::from(factor * probability),
                height: 0.,
                shift: 0.,
                end,
                end_distance: None,
                allow_invert: true,
            },
        )?;
    }

    for edge in state.roads.iter_mut() {
        edge.projected = state.projection.ribbon(
            &edge.raw,
            Ribbon {
                half_width: 0.16,
                height: 0.,
                shift: 0.,
                end,
                end_distance: None,
                allow_invert: true,
            },
        )?;
    }

    if let Some(d_rel) = lead_d_rel {
        let distance = d_rel * 2.;
        maximum = f64::from(float(clip(
            distance - (distance * 0.35).min(10.),
            0.,
            maximum,
        )));
    }

    let acceleration = state
        .acceleration
        .get(state.acceleration.len() / 4)
        .copied()
        .unwrap_or(0.);
    let alpha = 1. - state.clock.retention(1. - 0.05 / (0.1 + 0.05));
    let slow = 1. - state.clock.retention(1. - 0.05 / (1. + 0.05));
    state.filters.acceleration =
        float(1. - alpha) * state.filters.acceleration + float(alpha) * acceleration;
    state.filters.acceleration_slow =
        float(1. - slow) * state.filters.acceleration_slow + float(slow) * acceleration;

    let end = index(&state.path.raw, maximum);
    state.path.projected = state.projection.ribbon(
        &state.path.raw,
        Ribbon {
            half_width: 0.9,
            height: state.path_height,
            shift: 0.,
            end,
            end_distance: None,
            allow_invert: false,
        },
    )?;
    Ok(())
}

impl ModelRenderer {
    pub(super) fn update_model(&mut self, input: &Input<'_>) -> Result<(), Error> {
        let lead_d_rel = if input.valid("radarState")? {
            let lead = input.radar.get_lead_one()?;
            lead.get_status().then(|| f64::from(lead.get_d_rel()))
        } else {
            None
        };
        update_geometry(
            GeometryState {
                path: &mut self.common.path,
                lanes: &mut self.common.lanes,
                roads: &mut self.common.roads,
                probabilities: &self.common.probabilities,
                acceleration: &self.common.acceleration,
                projection: &self.common.projection,
                path_height: self.common.path_height,
                clock: &self.clock,
                filters: &mut self.filters,
            },
            lead_d_rel,
        )?;
        self.update_gradient()
    }
}
