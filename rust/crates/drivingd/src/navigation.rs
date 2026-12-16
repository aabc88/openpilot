//! N16 navigation input for eGPU and Jetlink models: carrot's
//! `map_client.MapInput` `navigation` half. Subscribed only while such a
//! graph is connected: navInstructionCarrot is invalid without a route and
//! must not join modeld's ordinary input checks.
use crate::Error;
use openpilot_cereal::log_capnp::event;
use openpilot_mapsd::output::{self, DEMAND_PATH};
use openpilot_messaging::{runtime::SubMaster, state::Options as SubscriberOptions};
use openpilot_modeld::navigation::{valhalla_type, MAX_NAVIGATION_DISTANCE_M, NAVIGATION_LEN};
use openpilot_params::Params;
use std::time::Duration;

/// `NavModelCommand`: 1 sends the next maneuver (the original input), 3 the
/// NOO input v0 (`crate::noo`, only for models trained on it), otherwise
/// the command half stays zero and only the map (mapsd) carries the route.
/// Replays of 117 held-out drives: N16 reads the 47 floats as noise (each
/// command moves the plan 1-3 deg, left and right alike), and nav turns at 4 s
/// went 3.92 -> 3.60 m with desire and 4.11 -> 3.81 m without once zeroed.
const COMMAND_PARAM: &str = "NavModelCommand";

#[derive(Default)]
pub struct NavigationInput {
    subscriber: Option<SubMaster>,
    demand_at: f64,
    params: Option<Params>,
    mode: i64,
    tracker: Tracker,
}

impl NavigationInput {
    fn read_mode(&mut self) -> i64 {
        if self.params.is_none() {
            self.params = Params::for_runtime().ok();
        }
        self.params
            .as_ref()
            .and_then(|params| params.get(COMMAND_PARAM).ok().flatten())
            .and_then(|value| String::from_utf8_lossy(&value).trim().parse().ok())
            .filter(|mode| matches!(mode, 1 | 3))
            .unwrap_or(0)
    }

    /// The `NavModelCommand` last read (0 before the first navigation frame).
    pub fn mode(&self) -> i64 {
        self.mode
    }
}

impl NavigationInput {
    /// Zeros unless `wanted` and a fresh (< 2 s) valid instruction exists;
    /// with `NavModelCommand` 3 the NOO vector `noo` gives it instead.
    pub fn update(
        &mut self,
        wanted: bool,
        speed: f64,
        noo: impl FnOnce() -> [f32; NAVIGATION_LEN],
    ) -> Result<[f32; NAVIGATION_LEN], Error> {
        if !wanted {
            self.subscriber = None;
            self.tracker = Tracker::default();
            return Ok([0.; NAVIGATION_LEN]);
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
            self.mode = self.read_mode();
        }
        if self.mode != 1 {
            self.subscriber = None;
            self.tracker = Tracker::default();
            return Ok(if self.mode == 3 {
                noo()
            } else {
                [0.; NAVIGATION_LEN]
            });
        }
        let subscriber = match &mut self.subscriber {
            Some(subscriber) => subscriber,
            None => self.subscriber.insert(SubMaster::for_runtime(
                &["navInstructionCarrot", "navRoute"],
                SubscriberOptions::default(),
            )?),
        };
        subscriber.update(Duration::ZERO)?;
        let topic = subscriber.state.topic("navInstructionCarrot")?;
        let now = crate::clock::monotonic();
        let Some(age) = instruction_age(topic, now) else {
            self.tracker = Tracker::default();
            return Ok([0.; NAVIGATION_LEN]);
        };
        let event::Which::NavInstructionCarrot(instruction) = topic.event()?.which()? else {
            self.tracker = Tracker::default();
            return Ok([0.; NAVIGATION_LEN]);
        };
        let maneuvers = instruction?.get_all_maneuvers()?;

        let mut steps = Vec::with_capacity(maneuvers.len() as usize);
        for maneuver in maneuvers.iter() {
            let cmd = valhalla_type(
                maneuver.get_type()?.to_str().unwrap_or(""),
                maneuver.get_modifier()?.to_str().unwrap_or(""),
            );
            steps.push((cmd.unwrap_or(0), f64::from(maneuver.get_distance())));
        }
        let route = subscriber.state.topic("navRoute")?;
        let route = if route.seen && route.valid {
            match route.event()?.which()? {
                event::Which::NavRoute(r) => Some(r?.get_carrot_route_id()),
                _ => None,
            }
        } else {
            None
        };
        // The map only extends the arrival window. Avoid reading the image
        // on ordinary approach frames or for tight right turns.
        let crossing = steps.first().is_some_and(|&(cmd, raw)| {
            cmd > 6 && !matches!(cmd, 10 | 11) && (raw == 0. || raw < speed * age)
        });
        let mapped = crossing
            && route.is_some_and(|id| {
                id != 0
                    && output::read(std::path::Path::new(output::PATH)).is_some_and(|m| {
                        m.valid
                            && m.route_id == id
                            && (0. ..0.5).contains(&(now - m.rendered_ns as f64 * 1e-9))
                    })
            });
        Ok(self.tracker.update(route, now, speed, age, mapped, &steps))
    }
}

#[derive(Default)]
struct Arrival {
    command: usize,
    start: f64,
    moving: f64,
    distance: f64,
}

/// Mirror NavigationInputTracker. Only an approach on the same route may
/// justify repeating a zero-distance command. Distance arithmetic stays f64
/// up to the final model input, including the 0 m and 3000 m boundaries.
#[derive(Default)]
pub struct Tracker {
    route: Option<u64>,
    last: Option<f64>,
    approach: Option<(usize, f64)>,
    arrival: Option<Arrival>,
}

fn vector(command: usize, distance: f64) -> [f32; NAVIGATION_LEN] {
    let mut out = [0.; NAVIGATION_LEN];
    out[command] = 1.;
    out[NAVIGATION_LEN - 1] = (distance / 100.) as f32;
    out
}

impl Tracker {
    pub fn update(
        &mut self,
        route: Option<u64>,
        now: f64,
        speed: f64,
        age: f64,
        mapped: bool,
        steps: &[(usize, f64)],
    ) -> [f32; NAVIGATION_LEN] {
        if self.route != route || self.last.is_some_and(|t| !(0. ..2.).contains(&(now - t))) {
            *self = Self::default();
        }
        self.route = route;
        let dt = now - self.last.replace(now).unwrap_or(now);
        let speed = if speed.is_finite() { speed.max(0.) } else { 0. };
        let traveled = speed * age;
        let limit = f64::from(MAX_NAVIGATION_DISTANCE_M);
        let upcoming = || {
            steps.iter().skip(1).find_map(|&(cmd, raw)| {
                let d = raw - traveled;
                (raw > 0. && (7..NAVIGATION_LEN - 1).contains(&cmd) && (0. ..=limit).contains(&d))
                    .then(|| vector(cmd, d))
            })
        };
        let fallback = || upcoming().unwrap_or([0.; NAVIGATION_LEN]);
        let Some(&(cmd, raw)) = steps.first().filter(|&&(c, d)| {
            (7..NAVIGATION_LEN - 1).contains(&c) && (0. ..=limit + traveled).contains(&d)
        }) else {
            *self = Self::default();
            return fallback();
        };
        let same_arrival = self.arrival.as_ref().is_some_and(|a| a.command == cmd);
        if !same_arrival && self.approach.map(|p| p.0) != Some(cmd) {
            self.approach = None;
            self.arrival = None;
        }
        if raw > 0. && raw >= traveled {
            self.approach = (raw <= 60.).then_some((cmd, now));
            if raw > 2. {
                self.arrival = None;
            }
            return vector(cmd, raw - traveled);
        }
        let city = matches!(cmd, 10 | 11 | 14 | 15);
        if !city {
            if let Some(next) = upcoming() {
                self.arrival = None;
                return next;
            }
        }
        let approached = self
            .approach
            .is_some_and(|(c, t)| c == cmd && (same_arrival || (0. ..=5.).contains(&(now - t))));
        if !(approached || (raw > 0. && raw <= 60.)) {
            self.arrival = None;
            return fallback();
        }
        if !same_arrival {
            self.arrival = Some(Arrival {
                command: cmd,
                start: now,
                moving: 0.,
                distance: (traveled - raw).max(0.),
            });
        }
        let Some(a) = self.arrival.as_mut() else {
            return fallback();
        };
        if speed >= 0.5 {
            a.moving += dt;
            if same_arrival {
                a.distance += speed * dt;
            }
        }
        let (meters, seconds) = if mapped && !matches!(cmd, 10 | 11) {
            (35., 6.)
        } else {
            (20., 4.)
        };
        if !(city && speed > 60. / 3.6)
            && a.distance <= meters
            && a.moving <= seconds
            && (0. ..=60.).contains(&(now - a.start))
        {
            return vector(cmd, 0.);
        }
        fallback()
    }
}

fn instruction_age(topic: &openpilot_messaging::state::Topic, now: f64) -> Option<f64> {
    if !topic.seen || !topic.valid {
        return None;
    }
    crate::bus::publication_age(topic, now).filter(|age| (0. ..2.).contains(age))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instruction_age_rejects_queued_future_or_unstamped_messages() {
        use openpilot_messaging::state::{Options, State};

        let make_inst = |log_mono_time: u64| {
            let mut msg = capnp::message::Builder::new_default();
            let mut ev = msg.init_root::<event::Builder<'_>>();
            ev.set_valid(true);
            ev.set_log_mono_time(log_mono_time);
            let _ = ev.init_nav_instruction_carrot();
            capnp::serialize::write_message_to_words(&msg)
        };

        let mut state = State::new(&["navInstructionCarrot"], Options::default()).unwrap();
        state.update(11.5, &[make_inst(10_000_000_000)]).unwrap();
        // Normal fresh message (published 1.6s ago, received 0.1s ago).
        let age = instruction_age(state.topic("navInstructionCarrot").unwrap(), 11.6).unwrap();
        assert!((age - 1.6).abs() < 1e-9);
        // Queued message (published 2.1s ago, even though received 0.1s ago) is rejected.
        state.update(12.0, &[make_inst(10_000_000_000)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
        // Future published timestamp or missing timestamp is rejected.
        state.update(12.05, &[make_inst(13_000_000_000)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
        state.update(12.08, &[make_inst(0)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
    }

    #[test]
    fn switching_to_noo_drops_the_previous_arrival() {
        let mut input = NavigationInput {
            demand_at: crate::clock::monotonic(),
            mode: 3,
            ..Default::default()
        };
        input
            .tracker
            .update(Some(1), 0., 3., 0., false, &[(15, 1.)]);
        let sent = input.update(true, 3., || [0.5; NAVIGATION_LEN]).unwrap();
        assert_eq!(sent, [0.5; NAVIGATION_LEN]);
        assert_eq!(
            input
                .tracker
                .update(Some(1), 0.1, 3., 0., false, &[(15, 0.)])[15],
            0.
        );
    }

    #[test]
    fn only_a_recent_approach_on_this_route_can_hold_zero() {
        let mut t = Tracker::default();
        let mut turn = |r, now, d| t.update(Some(r), now, 3., 0., false, &[(15, d)])[15];
        assert_eq!(turn(1, 0., 0.), 0.);
        assert_eq!(turn(1, 0.1, 1.), 1.);
        assert_eq!(turn(1, 0.2, 0.), 1.);
        assert_eq!(turn(2, 0.3, 0.), 0.);
        assert_eq!(turn(2, 0.4, 1.), 1.);
        assert_eq!(turn(2, 2.5, 0.), 0.);
    }

    #[test]
    fn a_map_can_extend_left_turns_but_not_tight_right_turns() {
        for (cmd, mapped, held) in [(15, true, 1.), (15, false, 0.), (10, true, 0.)] {
            let mut t = Tracker::default();
            t.update(Some(1), 0., 5., 0., mapped, &[(cmd, 2.)]);
            for i in 1..=5 {
                let nav = t.update(
                    Some(1),
                    f64::from(i),
                    5.,
                    0.,
                    mapped,
                    &[(cmd, 0.), (22, 100.)],
                );
                if i == 5 {
                    assert_eq!(nav[cmd], held);
                    assert_eq!(nav[22], 1. - held);
                }
            }
        }
    }
}
