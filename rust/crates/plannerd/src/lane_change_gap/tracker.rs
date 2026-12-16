use super::{GapLead, Plan, Reason};
use crate::{lead::Lead, Error};
use std::collections::VecDeque;
mod path;

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Input<P = Vec<f64>> {
    pub now: f64,
    pub direction: i32,
    pub speed: f64,
    pub yaw_rate: f64,
    pub path_t: P,
    pub path_x: P,
    pub path_y: P,
    pub primary: Option<Lead>,
    pub secondary: Option<Lead>,
    #[serde(default)]
    pub side_lead: Option<Lead>,
    pub blindspot: bool,
    pub valid: bool,
    pub legacy_side_input: bool,
    #[serde(default)]
    pub fast: bool,
}

#[derive(Debug)]
pub struct Tracker {
    direction: i32,
    started: f64,
    last_time: f64,
    heading: f64,
    ego_y: f64,
    primary_id: i32,
    history: VecDeque<(f64, f64, f64)>,
    target_ids: [Option<i32>; 2],
    targets_since: f64,
    previous_leads: [Option<GapLead>; 3],
    entry_ids: [i32; 2],
    selection_changed: bool,
    fast: bool,
    confirmed_since: Option<f64>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            direction: 0,
            started: 0.,
            last_time: 0.,
            heading: 0.,
            ego_y: 0.,
            primary_id: -1,
            history: VecDeque::new(),
            target_ids: [None; 2],
            targets_since: 0.,
            previous_leads: [None; 3],
            entry_ids: [-1; 2],
            selection_changed: false,
            fast: false,
            confirmed_since: None,
        }
    }
}

impl Tracker {
    pub const fn direction(&self) -> i32 {
        self.direction
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn update(&mut self, input: &Input) -> Result<Plan, Error> {
        self.update_frame(input, Plan::default(), false)
    }

    pub(crate) fn update_frame(
        &mut self,
        input: &Input<impl AsRef<[f64]>>,
        mut base: Plan,
        repeated: bool,
    ) -> Result<Plan, Error> {
        let active = matches!(input.direction, -1 | 1);
        if input.legacy_side_input
            || !active
            || !input.valid
            || !input.now.is_finite()
            || (repeated
                && (input.direction != self.direction
                    || input.fast != self.fast
                    || input.now != self.last_time))
        {
            self.reset();
            let reason = if input.legacy_side_input {
                Reason::LegacySideInput
            } else if active {
                Reason::InvalidInput
            } else {
                Reason::Inactive
            };
            return Ok(Plan {
                active,
                reason,
                ..Plan::default()
            });
        }
        let lead = GapLead::read(input.primary.as_ref());
        let second = GapLead::read(input.secondary.as_ref());
        let target = second.filter(|lead| lead.distance > 0.);
        let invalid_target = input.secondary.is_some_and(|lead| lead.status) && second.is_none();
        let selected_ids = [lead, second].map(|lead| lead.map_or(-1, |lead| lead.id));
        if self.direction != input.direction || self.fast != input.fast {
            self.reset();
            self.direction = input.direction;
            self.fast = input.fast;
            self.started = input.now;
            self.last_time = input.now;
            self.primary_id = lead.map_or(-1, |lead| lead.id);
            self.entry_ids = selected_ids;
        } else if !repeated
            && !(0. < input.now - self.last_time && input.now - self.last_time <= 0.15)
        {
            self.selection_changed = true;
        }
        let side = if self.fast {
            GapLead::read(input.side_lead.as_ref()).filter(|side| {
                side.distance > 0.
                    && lead.is_none_or(|l| side.id != l.id)
                    && target.is_none_or(|t| side.id != t.id)
            })
        } else {
            None
        };
        if self.fast {
            // Only the departing lead anchors the session; destination leads are
            // re-evaluated every frame and may appear, change or vanish.
            self.selection_changed |= selected_ids[0] != self.entry_ids[0];
        } else {
            self.selection_changed |= self.entry_ids != selected_ids;
        }

        // Reuse the plan buffers, but never carry relief through a failed check.
        let prior_reason = base.reason;
        let prior_clearance = base.clearance;
        let prior_confidence = base.confidence;
        base.active = true;
        base.primary_id = self.primary_id;
        base.targets.clear();
        base.targets.extend(target);
        base.targets.extend(side);
        base.entry_ids.clear();
        base.entry_ids.extend(self.entry_ids);
        base.selected_ids.clear();
        base.selected_ids.extend(selected_ids);
        base.clearance = 0.;
        base.confidence = 0.;
        base.fast = self.fast;
        if ![input.speed, input.yaw_rate].iter().all(|v| v.is_finite())
            || !(5. ..=35.).contains(&input.speed)
            || input.yaw_rate.abs() > 0.08
        {
            self.history.clear();
            self.selection_changed = true;
            self.last_time = input.now;
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::PoseOrSpeed,
                ..base
            });
        }
        if self.selection_changed {
            self.history.clear();
            self.last_time = input.now;
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::SelectedLeadsChanged,
                ..base
            });
        }
        let dt = input.now - self.last_time;
        self.ego_y += input.speed * (self.heading + input.yaw_rate * dt * 0.5).sin() * dt;
        self.heading += input.yaw_rate * dt;
        self.last_time = input.now;
        // At most three roles (primary, secondary, side_lead). A duplicate primary/secondary ID is rejected below.
        let current = [
            lead.filter(|a| target.is_none_or(|b| a.id != b.id)),
            target,
            side,
        ];
        let discontinuous = current.iter().flatten().any(|lead| {
            self.previous_leads
                .iter()
                .flatten()
                .find(|old| old.id == lead.id)
                .is_some_and(|old| {
                    (lead.distance - old.distance - old.relative_speed * dt).abs() > 2.
                        || (lead.speed - old.speed).abs() > 3.
                        || (lead.lateral - old.lateral).abs() > 0.8
                })
        });
        if !repeated {
            self.previous_leads = current;
        }
        if discontinuous {
            self.history.clear();
            self.targets_since = input.now;
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::TrackDiscontinuity,
                ..base
            });
        }
        if input.now - self.started > 6. || self.heading.abs() > 0.15 {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::SessionLimit,
                ..base
            });
        }
        let Some(lead) = lead
            .filter(|lead| lead.id == self.primary_id && 8. < lead.distance && lead.distance < 60.)
        else {
            self.history.clear();
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::PrimaryChanged,
                ..base
            });
        };
        if input.blindspot
            || invalid_target
            || second.is_some_and(|lead| lead.distance <= 3.)
            || (base.targets.is_empty() && !self.fast)
            || base.targets.iter().any(|target| target.id == lead.id)
        {
            self.targets_since = input.now;
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::DestinationUnconfirmed,
                ..base
            });
        }
        let ids = match (target, side) {
            (None, None) => [None, None],
            (Some(a), None) | (None, Some(a)) => [Some(a.id), None],
            (Some(a), Some(b)) => [Some(a.id.min(b.id)), Some(a.id.max(b.id))],
        };
        if ids != self.target_ids {
            if !self.fast {
                self.targets_since = input.now;
            }
            self.target_ids = ids;
        }
        if repeated
            && !matches!(
                prior_reason,
                Reason::ConfirmedDeparture | Reason::MovingInLaneCheck
            )
        {
            base.reason = prior_reason;
            return Ok(base);
        }
        let mut plan = self.check_path(input, lead, base, repeated)?;
        // A faster radar tick may withdraw or restrict clearance, never add it
        // or promote MovingInLaneCheck to ConfirmedDeparture.
        if repeated {
            match (prior_reason, plan.reason) {
                (Reason::ConfirmedDeparture, Reason::ConfirmedDeparture) => {
                    plan.clearance = plan.clearance.max(prior_clearance);
                    plan.confidence = plan.confidence.min(prior_confidence);
                }
                (Reason::MovingInLaneCheck, Reason::ConfirmedDeparture) => {
                    plan.clearance = 0.;
                    plan.confidence = plan.confidence.min(prior_confidence);
                    plan.reason = Reason::MovingInLaneCheck;
                }
                (
                    Reason::MovingInLaneCheck | Reason::ConfirmedDeparture,
                    Reason::MovingInLaneCheck,
                ) => {
                    plan.clearance = 0.;
                    plan.confidence = plan.confidence.min(prior_confidence);
                }
                _ => {}
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confirmed() -> Result<(Tracker, Input, Plan), Error> {
        let lead = Lead {
            status: true,
            radar: true,
            radar_track_id: 17,
            d_rel: 20.,
            v_lead: 30.,
            ..Lead::default()
        };
        let mut input = Input {
            now: 1.,
            direction: 1,
            speed: 30.,
            yaw_rate: 0.075,
            path_t: vec![0., 0.5, 1., 1.5, 2., 2.5, 3.],
            path_x: vec![0., 15., 30., 45., 60., 75., 90.],
            path_y: vec![0.; 7],
            primary: Some(lead),
            secondary: Some(Lead {
                radar_track_id: 21,
                d_rel: 75.,
                y_rel: 3.,
                ..lead
            }),
            side_lead: None,
            blindspot: false,
            valid: true,
            legacy_side_input: false,
            fast: false,
        };
        let mut tracker = Tracker::default();
        let mut plan = Plan::default();
        for i in 0..=20 {
            let t = f64::from(i) * 0.05;
            input.now = 1. + t;
            // Keep the front vehicle fixed in world coordinates.
            let heading = input.yaw_rate * t;
            let y = input.speed * (1. - heading.cos()) / input.yaw_rate;
            input.primary.as_mut().unwrap().y_rel =
                (y + lead.d_rel * heading.sin()) / heading.cos();
            plan = tracker.update(&input)?;
        }
        assert_eq!(plan.reason, Reason::ConfirmedDeparture);
        assert!(plan.confidence > 0.);
        Ok((tracker, input, plan))
    }

    #[test]
    fn a_faster_radar_tick_can_refresh_the_target_but_not_count_motion() -> Result<(), Error> {
        let (mut tracker, mut input, plan) = confirmed()?;
        let history = tracker.history.clone();
        let clearance = plan.clearance;
        input.secondary.as_mut().unwrap().d_rel -= 1.;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!(tracker.history, history);
        assert_eq!(plan.targets[0].distance, 74.);
        assert_eq!(plan.clearance, clearance);
        input.blindspot = true;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!(plan.reason, Reason::DestinationUnconfirmed);
        assert_eq!((plan.clearance, plan.confidence), (0., 0.));
        input.blindspot = false;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!((plan.clearance, plan.confidence), (0., 0.));
        Ok(())
    }

    #[test]
    fn a_lateral_shift_is_rechecked_without_advancing_the_path() -> Result<(), Error> {
        let (mut tracker, mut input, plan) = confirmed()?;
        let history = tracker.history.clone();
        input.primary.as_mut().unwrap().y_rel += 0.2;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!(plan.reason, Reason::UnconfirmedMotion);
        assert_eq!(plan.confidence, 0.);
        assert_eq!(tracker.history, history);
        Ok(())
    }

    #[test]
    fn target_swap_or_bad_pose_cancels_relief_between_frames() -> Result<(), Error> {
        let (mut tracker, mut input, plan) = confirmed()?;
        input.secondary.as_mut().unwrap().radar_track_id += 1;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!(plan.reason, Reason::SelectedLeadsChanged);
        assert_eq!(plan.confidence, 0.);

        let (mut tracker, mut input, plan) = confirmed()?;
        input.yaw_rate = f64::NAN;
        let plan = tracker.update_frame(&input, plan, true)?;
        assert_eq!(plan.reason, Reason::PoseOrSpeed);
        assert_eq!(plan.confidence, 0.);
        Ok(())
    }

    const SIM_V_EGO: f64 = 25.0;
    const SIM_T_FOLLOW: f64 = 0.7;
    const SIM_STOP_DISTANCE: f64 = 5.0;
    const SIM_MAX_ACCEL: f64 = 0.8;

    fn sim_lead(distance: f64, speed: f64, lateral: f64, track: i32) -> Lead {
        Lead {
            status: true,
            radar: true,
            radar_track_id: track,
            d_rel: distance,
            y_rel: lateral,
            v_rel: speed - SIM_V_EGO,
            v_lead: speed,
            a_lead_k: 0.0,
            ..Lead::default()
        }
    }

    struct SimOpts {
        fast: bool,
        lead_distance: f64,
        lead_speed: f64,
        direction: i32,
        yaw: f64,
        blindspot: bool,
        path_reentry: bool,
        second: Option<Lead>,
        second_from: Option<usize>,
        side: Option<Lead>,
        swap_primary_at: Option<usize>,
        frames: usize,
    }

    impl Default for SimOpts {
        fn default() -> Self {
            Self {
                fast: true,
                lead_distance: 60.0,
                lead_speed: 21.0,
                direction: -1,
                yaw: 0.04,
                blindspot: false,
                path_reentry: false,
                second: None,
                second_from: None,
                side: None,
                swap_primary_at: None,
                frames: 50,
            }
        }
    }

    fn simulate(opts: SimOpts) -> Result<(Tracker, Vec<Plan>, Vec<Lead>, Input), Error> {
        let mut tracker = Tracker::default();
        let mut heading = 0.0_f64;
        let mut ego_y = 0.0_f64;
        let mut plans = Vec::with_capacity(opts.frames);
        let mut leads = Vec::with_capacity(opts.frames);
        let dir = f64::from(opts.direction);
        let times: Vec<f64> = (0..81).map(|k| f64::from(k) * 0.05).collect();
        let xs: Vec<f64> = times.iter().map(|&t| SIM_V_EGO * t).collect();
        let mut last_input = Input {
            now: 10.0,
            direction: opts.direction,
            speed: SIM_V_EGO,
            yaw_rate: dir * opts.yaw,
            path_t: times.clone(),
            path_x: xs.clone(),
            path_y: vec![0.0; 81],
            primary: None,
            secondary: None,
            side_lead: opts.side,
            blindspot: opts.blindspot,
            valid: true,
            legacy_side_input: false,
            fast: opts.fast,
        };
        for i in 0..opts.frames {
            let t = 10.0 + (i as f64) * 0.05;
            if i > 0 {
                ego_y += SIM_V_EGO * (heading + dir * opts.yaw * 0.025).sin() * 0.05;
                heading += dir * opts.yaw * 0.05;
            }
            let distance = opts.lead_distance + (opts.lead_speed - SIM_V_EGO) * (i as f64) * 0.05;
            let radar_y = -(0.0 - ego_y - distance * heading.sin()) / heading.cos();
            let ys: Vec<f64> = times
                .iter()
                .zip(&xs)
                .map(|(&ts, &x)| {
                    let mut world_y = dir * (3.6 - (3.6 - dir * ego_y) * (-ts).exp());
                    if opts.path_reentry && ts > 2.0 {
                        world_y = 0.0;
                    }
                    (world_y - ego_y - x * heading.sin()) / heading.cos()
                })
                .collect();
            let track = if opts.swap_primary_at.is_some_and(|at| i >= at) {
                9
            } else {
                1
            };
            let primary = sim_lead(distance, opts.lead_speed, radar_y, track);
            let secondary = if opts.second_from.is_none_or(|from| i >= from) {
                opts.second
            } else {
                None
            };
            last_input = Input {
                now: t,
                direction: opts.direction,
                speed: SIM_V_EGO,
                yaw_rate: dir * opts.yaw,
                path_t: times.clone(),
                path_x: xs.clone(),
                path_y: ys,
                primary: Some(primary),
                secondary,
                side_lead: opts.side,
                blindspot: opts.blindspot,
                valid: true,
                legacy_side_input: false,
                fast: opts.fast,
            };
            plans.push(tracker.update(&last_input)?);
            leads.push(primary);
        }
        Ok((tracker, plans, leads, last_input))
    }

    fn sim_credit(plan: &Plan, primary: &Lead) -> Result<Vec<f64>, Error> {
        let horizons: Vec<f64> = (0..61).map(super::super::check_time).collect();
        plan.credit(
            Some(primary),
            &horizons,
            super::super::CreditInput {
                speed: SIM_V_EGO,
                max_accel: SIM_MAX_ACCEL,
                follow: SIM_T_FOLLOW,
                stop_distance: SIM_STOP_DISTANCE,
                ratio: 1.0,
            },
        )
    }

    #[test]
    fn fast_clear_destination_grants_full_follow_release_only_in_fast_mode() -> Result<(), Error> {
        let (_, plans, leads, _) = simulate(SimOpts::default())?;
        assert_eq!(plans.last().unwrap().confidence, 1.0);
        let values = sim_credit(plans.last().unwrap(), leads.last().unwrap())?;
        let max_val = values.iter().copied().fold(0.0_f64, f64::max);
        assert!((max_val - SIM_T_FOLLOW * SIM_V_EGO).abs() < 1e-9);
        assert_eq!(values[0], 0.0);

        // Ramp in without a step and start well before 1.0 s.
        let mut amounts = Vec::new();
        for (p, l) in plans.iter().zip(&leads) {
            let v = sim_credit(p, l)?;
            amounts.push(v.into_iter().fold(0.0_f64, f64::max));
        }
        let first = amounts.iter().position(|&a| a > 0.0).unwrap();
        assert!((first as f64) * 0.05 <= 1.0);
        assert!(amounts[first] < 0.5 * SIM_T_FOLLOW * SIM_V_EGO);
        assert!((amounts[first + 3] - SIM_T_FOLLOW * SIM_V_EGO).abs() < 1e-9);

        let (_, slow, slow_leads, _) = simulate(SimOpts {
            fast: false,
            ..SimOpts::default()
        })?;
        assert!(slow.iter().all(|p| p.confidence == 0.0));
        assert!(sim_credit(slow.last().unwrap(), slow_leads.last().unwrap())?
            .iter()
            .all(|&v| v == 0.0));
        Ok(())
    }

    #[test]
    fn fast_close_departing_lead_uses_moving_in_lane_check_and_blocks_credit() -> Result<(), Error> {
        for (distance, speed) in [(14.6, 24.6), (20.0, 24.7), (25.0, 20.0)] {
            let (_, plans, leads, _) = simulate(SimOpts {
                lead_distance: distance,
                lead_speed: speed,
                frames: 30,
                ..SimOpts::default()
            })?;
            let mut saw_moving_in_lane = false;
            for (plan, lead) in plans.iter().zip(&leads) {
                if plan.reason == Reason::MovingInLaneCheck {
                    saw_moving_in_lane = true;
                    assert_eq!(plan.clearance, 0.0);
                }
                if plan.clearance == 0.0 {
                    assert!(sim_credit(plan, lead)?.iter().all(|&v| v == 0.0));
                }
            }
            assert!(saw_moving_in_lane);
        }
        Ok(())
    }

    #[test]
    fn fast_blindspot_reentry_and_zero_yaw_never_grant_credit() -> Result<(), Error> {
        for opts in [
            SimOpts {
                blindspot: true,
                ..SimOpts::default()
            },
            SimOpts {
                path_reentry: true,
                ..SimOpts::default()
            },
            SimOpts {
                yaw: 0.0,
                ..SimOpts::default()
            },
        ] {
            let (_, plans, leads, _) = simulate(opts)?;
            for (p, l) in plans.iter().zip(&leads) {
                assert!(sim_credit(p, l)?.iter().all(|&v| v == 0.0));
            }
        }
        Ok(())
    }

    #[test]
    fn fast_side_lead_mid_manoeuvre_secondary_and_primary_swap() -> Result<(), Error> {
        let slower = sim_lead(12.0, 18.0, 3.5, 1105);
        let (_, plans, leads, _) = simulate(SimOpts {
            side: Some(slower),
            ..SimOpts::default()
        })?;
        assert!(sim_credit(plans.last().unwrap(), leads.last().unwrap())?
            .iter()
            .all(|&v| v == 0.0));

        let faster = sim_lead(12.0, 30.0, 3.5, 1105);
        let (_, plans, leads, _) = simulate(SimOpts {
            side: Some(faster),
            ..SimOpts::default()
        })?;
        assert!(sim_credit(plans.last().unwrap(), leads.last().unwrap())?
            .iter()
            .any(|&v| v > 0.0));
        assert_eq!(plans.last().unwrap().targets.last().unwrap().id, 1105);

        let far_target = sim_lead(120.0, 26.0, 3.5, 2);
        let (_, plans, leads, _) = simulate(SimOpts {
            second: Some(far_target),
            second_from: Some(20),
            ..SimOpts::default()
        })?;
        assert!(sim_credit(plans.last().unwrap(), leads.last().unwrap())?
            .iter()
            .any(|&v| v > 0.0));

        let (_, plans, leads, _) = simulate(SimOpts {
            swap_primary_at: Some(30),
            ..SimOpts::default()
        })?;
        assert!(sim_credit(&plans[25], &leads[25])?.iter().any(|&v| v > 0.0));
        for (p, l) in plans[30..].iter().zip(&leads[30..]) {
            assert!(sim_credit(p, l)?.iter().all(|&v| v == 0.0));
        }
        Ok(())
    }

    #[test]
    fn repeated_tick_cannot_promote_moving_in_lane_check_to_confirmed_departure()
    -> Result<(), Error> {
        // Frame 23 is right below the clearance threshold in MovingInLaneCheck (clearance == 0.0).
        let (mut tracker, plans, _, mut input) = simulate(SimOpts {
            lead_distance: 20.0,
            lead_speed: 24.7,
            frames: 24,
            ..SimOpts::default()
        })?;
        let plan = plans.last().unwrap().clone();
        assert_eq!(plan.reason, Reason::MovingInLaneCheck);
        assert_eq!(plan.clearance, 0.0);
        let prior_conf = plan.confidence;
        assert!(prior_conf > 0.0);

        // Shift lead 0.5 m aside (< 0.8 m discontinuity limit) on a repeated tick so
        // unguarded check_path would report ConfirmedDeparture; guard must block promotion.
        input.primary.as_mut().unwrap().y_rel -= 0.5;
        let repeated = tracker.update_frame(&input, plan, true)?;
        assert_eq!(repeated.reason, Reason::MovingInLaneCheck);
        assert_eq!(repeated.clearance, 0.0);
        assert!(repeated.confidence <= prior_conf);
        Ok(())
    }
}
