//! EV4 receive-side observations and stock navigation. Distances are in metres.
use super::super::{
    parser_inputs::{Channel, Inputs},
    wire::{get, Values},
    Error,
};
use super::Input;
use openpilot_cereal::car_capnp::car_state;
mod junction;
mod turn;

#[derive(Default)]
pub(in crate::brands::hyundai) struct Guidance {
    road_horizon: Vec<(f64, u8)>,
    previous_sign: u8,
    roundabout_frames: u16,
    tunnel_notice: u16,
    tunnel_banned: bool,
    pub(in crate::brands::hyundai) roundabout_hold: bool,
    pub(in crate::brands::hyundai) tunnel_hold: bool,
    turn: turn::Turn,
    junctions: junction::Junctions,
}

impl Guidance {
    // ADASIS broadcasts upcoming road classes before the vehicle reaches them.
    pub(super) fn road_segment(
        &mut self,
        traveled: f64,
        segment: &super::profile::Segment,
        path_changed: bool,
    ) {
        if path_changed || segment.route == 2 {
            self.road_horizon.clear();
        }
        if segment.road == 7 {
            return;
        }
        if segment.route == 2 {
            self.road_horizon.push((traveled, segment.road));
            return;
        }
        if segment.offset == 8191 {
            return;
        }
        self.road_class(traveled);
        let start = traveled + f64::from(segment.offset);
        self.road_horizon
            .retain(|&(d, _)| (d - start).abs() >= 15. || d <= traveled && d < start);
        self.road_horizon.push((start, segment.road));
        self.road_horizon.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.road_horizon.truncate(32);
    }

    pub(in crate::brands::hyundai) fn road_class(&mut self, traveled: f64) -> Option<u8> {
        let behind = self
            .road_horizon
            .partition_point(|&(start, _)| start <= traveled);
        if behind == 0 {
            return None;
        }
        if behind > 1 {
            self.road_horizon.drain(..behind - 1);
        }
        Some(self.road_horizon[0].1)
    }

    pub(in crate::brands::hyundai) fn update(
        &mut self,
        inputs: &Inputs,
        nav: &Input<'_>,
        odometer: f64,
        controlled_segment: bool,
        mut out: car_state::Builder<'_>,
    ) -> Result<(), Error> {
        let now = nav.last_update;
        if inputs.message_fresh(Channel::Cam, "ADRV_0x1ea", 32, now, 150_000_000) {
            let packed = inputs.cam.signal("ADRV_0x1ea", "SET_ME_FF")? as u8;
            let (lane, count) = (packed >> 4, packed & 15);
            if lane > 0 && lane <= count && count < 15 {
                out.set_vehicle_navi_current_lane(lane);
                out.set_vehicle_navi_lane_count(count);
            }
        }
        if let Some(power) = drive_power(inputs, now)? {
            out.set_ev_drive_power_estimate_valid(true);
            out.set_ev_drive_power_estimate_kw(power as f32);
        }
        let hda = nav.hda.filter(|_| {
            nav.hda_timestamp > 0
                && now
                    .checked_sub(nav.hda_timestamp)
                    .is_some_and(|v| v <= 2_000_000_000)
        });
        let link = hda
            .map(|v| get(v, "LinkClass"))
            .transpose()?
            .unwrap_or_default() as u8;
        let fork = hda
            .map(|v| get(v, "Frwinfo"))
            .transpose()?
            .unwrap_or_default() as u8;
        out.set_vehicle_navi_curve_road_allowed((1..=3).contains(&link));
        out.set_vehicle_navi_controlled_access_road(
            hda.is_some() && (link == 1 || controlled_segment),
        );
        let sign = inputs
            .captured("ccnc_0x162")?
            .and_then(|v| v.get("SIGNS").copied())
            .unwrap_or_default() as u8;
        if sign == 24 && self.previous_sign != 24 {
            self.roundabout_frames = 2000;
        }
        self.previous_sign = sign;
        self.roundabout_frames = self.roundabout_frames.saturating_sub(1);
        self.tunnel_notice = if sign == 16 {
            6000
        } else {
            self.tunnel_notice.saturating_sub(1)
        };
        let tunnel = hda
            .and_then(|v| v.get("TunnelExist"))
            .is_some_and(|v| *v > 0.);
        self.tunnel_banned = tunnel && (self.tunnel_banned || self.tunnel_notice > 0);
        out.set_navi_tunnel(self.tunnel_hold && self.tunnel_banned);
        out.set_navi_roundabout(
            self.roundabout_hold
                && self.roundabout_frames > 0
                && out.reborrow_as_reader().get_v_ego() < 60. / 3.6,
        );
        self.turn.update(inputs, link, odometer, out.reborrow())?;
        self.junctions
            .update(inputs, nav, link, fork, odometer, out)
    }
}

fn drive_power(inputs: &Inputs, now: u64) -> Result<Option<f64>, Error> {
    let fresh = |name, age| -> Result<Option<Values>, Error> {
        inputs
            .message_fresh(Channel::Pt, name, 32, now, age)
            .then(|| inputs.values(Channel::Pt, name))
            .transpose()
    };
    if let Some(v) = fresh("EV4_DISPLAY_POWER_ESTIMATE", 450_000_000)? {
        return Ok(Some(get(&v, "DISPLAY_POWER_ESTIMATE")?));
    }
    let Some(front) = fresh("EV4_DRIVE_MOTOR_ESTIMATE", 150_000_000)? else {
        return Ok(None);
    };
    let torque_rpm = |v: &Values| -> Result<f64, Error> {
        Ok(get(v, "MOTOR_TORQUE_ESTIMATE")? * get(v, "MOTOR_SPEED")?)
    };
    let mut total = torque_rpm(&front)?;
    if let Some(rear) = fresh("EV4_REAR_DRIVE_MOTOR_ESTIMATE", 150_000_000)? {
        total += torque_rpm(&rear)?;
    } else if inputs.pt.raw.contains_key(&0x10a) {
        return Ok(None);
    }
    Ok(Some(total * std::f64::consts::TAU / 60_000.))
}

#[cfg(test)]
mod road_tests {
    use super::{super::profile::Segment, Guidance};

    #[test]
    fn a_future_motorway_does_not_change_the_current_road_class() {
        let mut nav = Guidance::default();
        let mut segment = Segment {
            road: 4,
            route: 1,
            path: 1,
            offset: 0,
        };
        nav.road_segment(10., &segment, false);
        segment.road = 1;
        segment.offset = 100;
        nav.road_segment(10., &segment, false);
        assert_eq!(nav.road_class(109.), Some(4));
        assert_eq!(nav.road_class(110.), Some(1));
        segment.offset = 8191;
        nav.road_segment(111., &segment, true);
        assert_eq!(nav.road_class(111.), None);
        segment.route = 2;
        nav.road_segment(112., &segment, false);
        assert_eq!(nav.road_class(112.), Some(1));
    }
}
