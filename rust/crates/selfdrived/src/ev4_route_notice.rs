//! Display-only EV4 route notices. Never infer an exit direction from a road junction.

use crate::controller::Error;
use openpilot_cereal::{
    car_capnp::car_state,
    custom_capnp::carrot_man,
    log_capnp::onroad_event::EventName,
};

pub const ATC_PRE_LANE_EXTRA_LANE_DIST_M: f64 = 500.0;
pub const ATC_PRE_LANE_MAX_SCALED_DIST_M: f64 = 3500.0;

/// Distance reserved for lane preparation. This does not authorize a lane change.
pub fn freeway_prep_distance(lanes_needed: i32, base_distance: f64) -> f64 {
    let base = 0.0_f64.max(base_distance);
    if !(base > 0.0) {
        return 0.0;
    }
    let cap = base.max(ATC_PRE_LANE_MAX_SCALED_DIST_M);
    let extra_lanes = f64::from(lanes_needed.saturating_sub(1).max(0));
    cap.min(base + extra_lanes * ATC_PRE_LANE_EXTRA_LANE_DIST_M)
}

#[derive(Clone, Debug)]
pub struct Ev4RouteNotice {
    candidate: Option<EventName>,
    since: f64,
    last: f64,
    last_guidance: f64,
    shown: bool,
}

impl Default for Ev4RouteNotice {
    fn default() -> Self {
        Self {
            candidate: None,
            since: 0.0,
            last: -1e9,
            last_guidance: -1e9,
            shown: false,
        }
    }
}

impl Ev4RouteNotice {
    pub fn update(
        &mut self,
        cs: car_state::Reader<'_>,
        nav: carrot_man::Reader<'_>,
        valid: bool,
        prep_distance: f64,
        now: f64,
    ) -> Result<Option<EventName>, Error> {
        let continuous = (0.0..=0.25).contains(&(now - self.last));
        let external = nav.get_external_route_active();
        let can_valid = cs.get_can_valid();
        let mut candidate = None;

        if !valid || external || !can_valid || !continuous {
            self.last_guidance = -1e9;
        }
        if valid
            && can_valid
            && cs.get_vehicle_navi_mainline()
            && cs.get_vehicle_navi_turn_source() == 1
            && !external
        {
            let distance = f64::from(cs.get_vehicle_navi_turn_distance());
            let lane = i32::from(cs.get_vehicle_navi_current_lane());
            let count = i32::from(cs.get_vehicle_navi_lane_count());
            let mapped = i32::from(cs.get_vehicle_navi_mapped_lane_count());
            let turn_info = i32::from(cs.get_vehicle_navi_turn_info());
            let x_dist = nav.get_x_dist_to_turn();

            if turn_info > 0 && distance > 0.0 {
                self.last_guidance = now;
            }
            // Only extend the manual reminder on a confirmed multi-lane approach.
            // Keep the automatic start distance, direction and driver veto separate.
            if nav.get_vehicle_navi_atc_active()
                && nav.get_atc_type()?.to_str()? == "fork right prepare"
                && nav.get_x_turn_info() == 4
                && turn_info == 4
                && !cs.get_vehicle_navi_turn_distance_unconfirmed()
                && (f64::from(x_dist) - distance).abs() <= 30.0
                && lane >= 1
                && lane <= count - 2
                && count == mapped
                && count < 15
                && !cs.get_vehicle_navi_fork_lane_hold()
                && distance > 500.0
                && distance <= freeway_prep_distance(count - lane, prep_distance)
            {
                candidate = Some(EventName::CheckExitLane);
            } else {
                // The head unit can explicitly withdraw guidance (0x08) as an exit
                // approaches. Keep the stale direction out of both steering and speech.
                let jd = f64::from(cs.get_vehicle_navi_junction_distance());
                if (0.0..=3.0).contains(&(now - self.last_guidance))
                    && cs.get_vehicle_navi_turn_display_type() == 0x08
                    && turn_info < 0
                    && x_dist <= 0
                    && cs.get_vehicle_navi_junction_type() == 1
                    && matches!(cs.get_vehicle_navi_junction_side(), 1 | 2)
                    && jd > 0.0
                    && jd <= 250.0
                {
                    candidate = Some(EventName::CheckRouteGuidance);
                }
            }
        }

        if candidate != self.candidate || !continuous {
            self.candidate = candidate;
            self.since = now;
            self.shown = false;
        }
        self.last = now;
        if let Some(event) = candidate {
            if !self.shown && now - self.since >= 0.5 {
                self.shown = true;
                return Ok(Some(event));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        events::{Catalog, Events},
        state::EventType,
    };

    struct Approach {
        cs: capnp::message::Builder<capnp::message::HeapAllocator>,
        nav: capnp::message::Builder<capnp::message::HeapAllocator>,
    }

    impl Approach {
        fn new() -> Self {
            let mut cs = capnp::message::Builder::new_default();
            {
                let mut b = cs.init_root::<car_state::Builder<'_>>();
                b.set_can_valid(true);
                b.set_vehicle_navi_mainline(true);
                b.set_vehicle_navi_turn_source(1);
                b.set_vehicle_navi_turn_info(4);
                b.set_vehicle_navi_turn_distance(1987.0);
                b.set_vehicle_navi_current_lane(3);
                b.set_vehicle_navi_lane_count(5);
                b.set_vehicle_navi_mapped_lane_count(5);
            }
            let mut nav = capnp::message::Builder::new_default();
            {
                let mut b = nav.init_root::<carrot_man::Builder<'_>>();
                b.set_external_route_active(false);
                b.set_vehicle_navi_atc_active(true);
                b.set_atc_type("fork right prepare");
                b.set_x_turn_info(4);
                b.set_x_dist_to_turn(1987);
            }
            Self { cs, nav }
        }

        fn cs_mut(&mut self) -> car_state::Builder<'_> {
            self.cs.get_root::<car_state::Builder<'_>>().unwrap()
        }

        fn nav_mut(&mut self) -> carrot_man::Builder<'_> {
            self.nav.get_root::<carrot_man::Builder<'_>>().unwrap()
        }

        fn cs(&self) -> car_state::Reader<'_> {
            self.cs.get_root_as_reader::<car_state::Reader<'_>>().unwrap()
        }

        fn nav(&self) -> carrot_man::Reader<'_> {
            self.nav
                .get_root_as_reader::<carrot_man::Reader<'_>>()
                .unwrap()
        }
    }

    #[test]
    fn freeway_prep_distance_scales_and_caps() {
        assert_eq!(freeway_prep_distance(2, 0.0), 0.0);
        assert_eq!(freeway_prep_distance(2, -100.0), 0.0);
        assert_eq!(freeway_prep_distance(2, f64::NAN), 0.0);
        assert_eq!(freeway_prep_distance(0, 2000.0), 2000.0);
        assert_eq!(freeway_prep_distance(1, 2000.0), 2000.0);
        assert_eq!(freeway_prep_distance(2, 2000.0), 2500.0);
        assert_eq!(freeway_prep_distance(3, 2000.0), 3000.0);
        assert_eq!(freeway_prep_distance(5, 2000.0), 3500.0);
        assert_eq!(freeway_prep_distance(2, 3400.0), 3500.0);
        // Cap is max(base, 3500.0), so base > 3500 preserves base.
        assert_eq!(freeway_prep_distance(3, 4000.0), 4000.0);
    }

    #[test]
    fn preparation_notice_only_once_and_only_for_confirmed_approach() {
        let events = Events::new(Catalog::load(true).unwrap());
        let cats: Vec<_> = events
            .categories(EventName::CheckExitLane)
            .map(|c| c.category)
            .collect();
        assert_eq!(cats, vec![EventType::Warning]);

        for case in [
            "expected",
            "disabled",
            "external",
            "already_near",
            "no_lane",
            "different_map",
            "unconfirmed",
            "hold",
        ] {
            let mut notice = Ev4RouteNotice::default();
            let mut app = Approach::new();
            app.nav_mut()
                .set_external_route_active(case == "external");
            app.cs_mut().set_vehicle_navi_fork_lane_hold(case == "hold");
            app.cs_mut()
                .set_vehicle_navi_turn_distance_unconfirmed(case == "unconfirmed");
            app.cs_mut().set_vehicle_navi_current_lane(match case {
                "no_lane" => 0,
                "already_near" => 4,
                _ => 3,
            });
            app.cs_mut()
                .set_vehicle_navi_mapped_lane_count(if case == "different_map" { 4 } else { 5 });
            let prep = if case == "disabled" { 0.0 } else { 2000.0 };
            let alerts: Vec<_> = (0..100)
                .filter_map(|i| {
                    notice
                        .update(app.cs(), app.nav(), true, prep, i as f64 / 20.0)
                        .unwrap()
                })
                .collect();
            let expected = if case == "expected" {
                vec![EventName::CheckExitLane]
            } else {
                Vec::new()
            };
            assert_eq!(alerts, expected, "case={case}");
        }
    }

    #[test]
    fn manual_exit_reminder_scales_only_with_confirmed_lane_count() {
        for (lane, count, limit, first) in [
            (3u8, 5u8, 2000.0, 2500i32),
            (2, 5, 2000.0, 3000),
            (1, 6, 2000.0, 3500),
            (2, 4, 3400.0, 3500),
        ] {
            let mut notice = Ev4RouteNotice::default();
            let mut app = Approach::new();
            {
                let mut cs = app.cs_mut();
                cs.set_vehicle_navi_current_lane(lane);
                cs.set_vehicle_navi_lane_count(count);
                cs.set_vehicle_navi_mapped_lane_count(count);
            }
            let mut alerts = Vec::new();
            for i in 0..100 {
                let d = first + 20 - i;
                app.cs_mut().set_vehicle_navi_turn_distance(d as f32);
                app.nav_mut().set_x_dist_to_turn(d);
                if notice
                    .update(app.cs(), app.nav(), true, limit, i as f64 / 20.0)
                    .unwrap()
                    == Some(EventName::CheckExitLane)
                {
                    alerts.push(i);
                }
            }
            assert_eq!(alerts, vec![30], "lane={lane} count={count} limit={limit}");
            assert_eq!(
                app.nav().get_atc_type().unwrap().to_str().unwrap(),
                "fork right prepare"
            );
        }
    }

    #[test]
    fn check_exit_lane_rejects_zero_lane_count_without_underflow_and_non_finite_distance() {
        let mut notice = Ev4RouteNotice::default();
        let mut app = Approach::new();
        app.cs_mut().set_vehicle_navi_lane_count(0);
        app.cs_mut().set_vehicle_navi_mapped_lane_count(0);
        app.cs_mut().set_vehicle_navi_current_lane(1);
        for i in 0..30 {
            assert_eq!(
                notice
                    .update(app.cs(), app.nav(), true, 2000.0, i as f64 / 20.0)
                    .unwrap(),
                None
            );
        }

        let mut app2 = Approach::new();
        app2.cs_mut().set_vehicle_navi_turn_distance(f32::NAN);
        let mut notice2 = Ev4RouteNotice::default();
        for i in 0..30 {
            assert_eq!(
                notice2
                    .update(app2.cs(), app2.nav(), true, 2000.0, i as f64 / 20.0)
                    .unwrap(),
                None
            );
        }
    }

    #[test]
    fn withdrawn_guidance_notice_never_infers_direction() {
        let events = Events::new(Catalog::load(true).unwrap());
        let cats: Vec<_> = events
            .categories(EventName::CheckRouteGuidance)
            .map(|c| c.category)
            .collect();
        assert_eq!(cats, vec![EventType::Warning]);

        for case in [
            "expected",
            "expected_left",
            "no_history",
            "no_exit",
            "too_far",
            "nan_distance",
            "zero_distance",
            "external",
            "invalid",
            "gap",
            "brief",
            "stale_guidance",
        ] {
            let mut notice = Ev4RouteNotice::default();
            let mut app = Approach::new();
            if case != "no_history" {
                notice.update(app.cs(), app.nav(), true, 0.0, 0.0).unwrap();
            }
            {
                let mut cs = app.cs_mut();
                cs.set_vehicle_navi_turn_display_type(0x08);
                cs.set_vehicle_navi_turn_info(-1);
                cs.set_vehicle_navi_junction_type(1);
                cs.set_vehicle_navi_junction_side(match case {
                    "no_exit" => 0,
                    "expected_left" => 1,
                    _ => 2,
                });
                cs.set_vehicle_navi_junction_distance(match case {
                    "too_far" => 600.0,
                    "nan_distance" => f32::NAN,
                    "zero_distance" => 0.0,
                    _ => 88.0,
                });
            }
            {
                let mut nav = app.nav_mut();
                nav.set_vehicle_navi_atc_active(false);
                nav.set_external_route_active(case == "external");
                nav.set_x_dist_to_turn(0);
                nav.set_x_turn_info(-1);
                nav.set_atc_type("none");
            }
            if case == "stale_guidance" {
                // Keep continuous 0.1s ticks without display_type 0x08 until >3.0s past guidance,
                // then withdraw guidance and confirm last_guidance expired.
                app.cs_mut().set_vehicle_navi_turn_display_type(0x00);
                for k in 1..=32 {
                    assert_eq!(
                        notice
                            .update(app.cs(), app.nav(), true, 0.0, k as f64 * 0.1)
                            .unwrap(),
                        None
                    );
                }
                app.cs_mut().set_vehicle_navi_turn_display_type(0x08);
                for k in 33..60 {
                    assert_eq!(
                        notice
                            .update(app.cs(), app.nav(), true, 0.0, k as f64 * 0.1)
                            .unwrap(),
                        None
                    );
                }
                continue;
            }
            let end = if case == "brief" { 8 } else { 100 };
            let offset = if case == "gap" { 1.0 } else { 0.0 };
            let alerts: Vec<_> = (1..end)
                .filter_map(|i| {
                    notice
                        .update(
                            app.cs(),
                            app.nav(),
                            case != "invalid",
                            0.0,
                            i as f64 / 20.0 + offset,
                        )
                        .unwrap()
                })
                .collect();
            let expected = if matches!(case, "expected" | "expected_left") {
                vec![EventName::CheckRouteGuidance]
            } else {
                Vec::new()
            };
            assert_eq!(alerts, expected, "case={case}");
            assert_eq!(app.nav().get_x_turn_info(), -1);
            assert_eq!(app.nav().get_atc_type().unwrap().to_str().unwrap(), "none");
        }
    }
}
