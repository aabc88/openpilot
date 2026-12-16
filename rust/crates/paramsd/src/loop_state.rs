use crate::{
    estimator::Estimator,
    types::{Event, Input},
    wire, Error,
};
use openpilot_messaging::state::State;

pub struct Output {
    pub packet: Option<Vec<u8>>,
    pub cache: bool,
    pub gps: Option<Vec<u8>>,
}
pub struct LoopState {
    pub estimator: Estimator,
    pub gps_service: String,
    pub debug: bool,
    pub simulation: bool,
}
fn order_simulated(events: &mut Vec<Event>, active: bool) {
    let measurement = |event: &Event| match &event.input {
        Input::Pose(pose) => pose.time,
        _ => event.time,
    };
    events.retain(|event| measurement(event).is_finite() && measurement(event) > 0.);
    // A paused filter has no rewind history. An older pose must not be
    // applied after the car sample that resumes learning (or vice versa).
    if !active {
        events.sort_by(|a, b| measurement(a).total_cmp(&measurement(b)));
    }
}

impl LoopState {
    pub fn step(&mut self, state: &State, timestamp: u64) -> Result<Output, Error> {
        let valid = state.all_checks(&[])?;
        if valid {
            let mut topics: Vec<_> = state
                .topics()
                .iter()
                .filter(|topic| topic.updated)
                .collect();
            topics.sort_by_key(|topic| topic.log_mono_time);
            if self.simulation {
                let mut events = topics
                    .into_iter()
                    .map(|topic| wire::decode_event(topic.event()?))
                    .collect::<Result<Vec<_>, Error>>()?;
                order_simulated(&mut events, self.estimator.active);
                for event in events {
                    self.estimator.handle(event)?;
                }
            } else {
                for topic in topics {
                    self.estimator.handle(wire::decode_event(topic.event()?)?)?;
                }
            }
        }
        let mut gps_bytes = None;
        let gps = state.topic(&self.gps_service)?;
        if gps.updated {
            if let Input::Gps {
                fix: true,
                latitude,
                longitude,
                bearing,
            } = wire::decode_event(gps.event()?)?.input
            {
                let mut text = String::from("{\"latitude\": ");
                for (i, value) in [latitude, longitude, bearing].into_iter().enumerate() {
                    openpilot_runtime_core::python_float::write_float(value, &mut text)
                        .map_err(|_| Error::Contract("GPS number formatting"))?;
                    text.push_str([", \"longitude\": ", ", \"bearing\": ", "}"][i]);
                }
                gps_bytes = Some(text.into_bytes());
            }
        }
        let packet = if state.topic("livePose")?.updated {
            Some(wire::encode(
                &self.estimator.parameters(valid, self.debug)?,
                timestamp,
            )?)
        } else {
            None
        };
        Ok(Output {
            cache: packet.is_some() && state.frame() % 1200 == 0,
            packet,
            gps: gps_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Pose;

    fn pose(time: f64) -> Event {
        Event {
            time: 11.,
            input: Input::Pose(Pose {
                time,
                angular: [0.; 3],
                angular_std: [0.01; 3],
                yaw_valid: true,
                roll: 0.,
                roll_std: 0.01,
                sensors_ok: true,
                posenet_ok: true,
            }),
        }
    }

    fn car() -> Event {
        Event {
            time: 10.,
            input: Input::Car {
                speed: 2.,
                steering: 0.,
            },
        }
    }

    #[test]
    fn resume_uses_measurements_in_both_directions() {
        let mut events = vec![car(), pose(9.98878), pose(0.), pose(f64::NAN)];
        order_simulated(&mut events, false);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].input, Input::Pose(_)));
        let mut events = vec![pose(10.008), car()];
        order_simulated(&mut events, false);
        assert!(matches!(events[0].input, Input::Car { .. }));
        let mut events = vec![car(), pose(9.98878)];
        order_simulated(&mut events, true);
        assert!(matches!(events[0].input, Input::Car { .. }));
    }
}
