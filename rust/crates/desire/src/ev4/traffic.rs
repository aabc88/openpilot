//! Short-lived radar track history for EV4 automatic passing and return.
use super::{Road, Track};
use crate::types::Input;
use std::collections::VecDeque;

const MAX_RADAR_INTERVAL_S: f64 = 0.2;
const LEFT_BSD_CLEAR_S: f64 = 7.0;
const OPENING_PROJECTION_S: f64 = 2.5;
const MAX_TRACK_HISTORY_S: f64 = 3.0;
const MAX_TRACK_SAMPLES: usize = 80;
const MIN_TREND_S: f64 = 1.0;
const RIGHT_CHANGE_RANGE_M: f64 = 100.0;
const LOST_CLOSING_TTC_S: f64 = 10.0;
const LOST_CLOSING_HOLD_S: f64 = 2.0;

#[derive(Default)]
struct Motion {
    samples: VecDeque<(f64, f64, f64)>,
    id: Option<i32>,
}

impl Motion {
    fn update(&mut self, stamp: f64, tracks: &[Track]) {
        // Select nearest positive-range non-cut-in track BEFORE filtering for
        // radar ID so a closer vision-only vehicle clears stale radar history.
        let Some(track) = tracks
            .iter()
            .filter(|t| !t.cut_in && t.distance > 0. && t.path.abs() <= 5.2)
            .min_by(|a, b| a.distance.total_cmp(&b.distance))
            .filter(|t| t.radar_id().is_some() && t.distance.is_finite() && t.relative.is_finite())
        else {
            *self = Self::default();
            return;
        };
        let id = track.radar_id();
        if self.id != id
            || self.samples.back().is_some_and(|&(last, d, v)| {
                (track.distance - d - v * (stamp - last)).abs() > 1.5
                    || (track.relative - v).abs() > 2.
            })
        {
            self.samples.clear();
        }
        self.id = id;
        while self.samples.len() >= MAX_TRACK_SAMPLES
            || self
                .samples
                .front()
                .is_some_and(|s| stamp - s.0 > MAX_TRACK_HISTORY_S)
        {
            self.samples.pop_front();
        }
        self.samples
            .push_back((stamp, track.distance, track.relative));
    }

    fn matches(&self, track: &Track) -> bool {
        !track.cut_in
            && self.id.is_some()
            && track.radar_id() == self.id
            && self
                .samples
                .back()
                .is_some_and(|&(_, d, _)| (track.distance - d).abs() < 1.)
    }

    fn raw_trend(&self) -> Option<f64> {
        let &(first, start, _) = self.samples.front()?;
        let &(end, d, _) = self.samples.back()?;
        (end - first >= MIN_TREND_S).then(|| (d - start) / (end - first))
    }

    fn trend(&self, track: &Track) -> Option<f64> {
        self.matches(track).then(|| self.raw_trend()).flatten()
    }

    fn opening(&self, track: &Track, trend: f64) -> f64 {
        self.samples
            .iter()
            .fold(trend.min(track.relative), |v, t| v.min(t.2))
            .max(0.)
    }
}

struct Cancelled {
    side: u8,
    lead: Option<i32>,
    range: f64,
    missing: Option<f64>,
    lost: bool,
    passed: Option<f64>,
    saw_bsd: bool,
}

#[derive(Default)]
pub(super) struct Traffic {
    lead: Motion,
    left: Motion,
    right: Motion,
    last: Option<(f64, f64)>,
    left_clear: Option<f64>,
    hold: f64,
    pub(super) changed: bool,
    cancelled: Option<Cancelled>,
}

impl Traffic {
    pub(super) fn record(&mut self, side: u8) {
        self.cancelled = (self.last.is_some() && matches!(side, 1 | 2)).then(|| Cancelled {
            side,
            lead: self.lead.id,
            range: self.lead.samples.back().map_or(0., |s| s.1),
            missing: None,
            lost: false,
            passed: None,
            saw_bsd: false,
        });
    }

    pub(super) fn changed_after_cancel(&self, i: &Input, r: &Road) -> Option<u8> {
        let c = self.cancelled.as_ref()?;
        if c.side == 2 {
            return (c.saw_bsd
                && r.rear_available
                && !i.car.right_blindspot
                && !r.oem_blind[1]
                && !r.rear_block[1]
                && self.right.samples.is_empty())
            .then_some(2);
        }
        let trend = self.lead.raw_trend()?;
        let &(_, d0, _) = self.lead.samples.front()?;
        let &(_, _, v) = self.lead.samples.back()?;
        if trend >= -0.5 || v >= -0.5 || i.car.left_blindspot {
            return None;
        }
        let changed = if c.lead.is_none() {
            c.lost
        } else {
            (c.lost || self.lead.id != c.lead) && d0 > c.range + 8.
        };
        changed.then_some(1)
    }

    pub(super) fn update(&mut self, i: &Input, r: &Road, enabled: bool) {
        let stamp = r.md_mono_time as f64 * 1e-9;
        let now = i.indicator.now;
        if !(enabled
            && i.car.can_valid
            && i.indicator.assistant_valid
            && r.radar_valid
            && stamp.is_finite()
            && stamp > 0.
            && now.is_finite())
        {
            *self = Self::default();
            return;
        }
        let blind = i.car.left_blindspot || r.oem_blind[0] || r.vision_blind[0];
        if blind {
            self.left_clear = None;
        }
        if let Some((old, receipt)) = self.last {
            let fresh = (0. ..MAX_RADAR_INTERVAL_S).contains(&(now - receipt));
            if stamp == old && fresh {
                return;
            }
            if !(fresh && stamp > old && stamp - old < MAX_RADAR_INTERVAL_S) {
                *self = Self::default();
            }
        }
        self.last = Some((stamp, now));
        let lead = Track {
            distance: r.distance,
            relative: r.relative,
            radar: r.lead && r.radar,
            radar_track_id: if r.lead {
                i32::try_from(r.id).unwrap_or(-1)
            } else {
                -1
            },
            ..Track::default()
        };
        self.lead.update(stamp, &[lead]);
        self.left.update(stamp, &r.tracks[0]);
        let prev = self.right.samples.back().copied();
        self.right.update(stamp, &r.tracks[1]);
        if !blind {
            self.left_clear.get_or_insert(stamp);
        }
        let lost = prev.filter(|_| self.right.samples.len() <= 1);
        if lost.is_some_and(|(_, d, v)| d > 5. && d + v * LOST_CLOSING_TTC_S < 0.) {
            self.hold = stamp + LOST_CLOSING_HOLD_S;
        }
        self.changed = stamp < self.hold
            || lost.is_some_and(|(_, d, _)| d < RIGHT_CHANGE_RANGE_M)
            || (self.right.samples.len() == 1 && self.right.samples[0].1 < RIGHT_CHANGE_RANGE_M);
        if let Some(c) = self.cancelled.as_mut() {
            if c.side == 1 {
                if !r.lead {
                    let since = c.missing.get_or_insert(stamp);
                    c.lost |= stamp - *since >= 2.;
                } else {
                    c.missing = None;
                }
            } else {
                if let (Some(trend), Some(&(_, d, _))) =
                    (self.right.raw_trend(), self.right.samples.back())
                {
                    if trend < -1. && d <= 5. {
                        c.passed = Some(stamp);
                    }
                }
                c.saw_bsd |= c.passed.is_some_and(|t| stamp - t <= 5.) && r.oem_blind[1];
            }
        }
    }

    pub(super) fn right_gap(&self, track: &Track, ego: f64) -> bool {
        let v = self
            .right
            .trend(track)
            .map_or(track.relative.min(0.), |trend| {
                track
                    .relative
                    .min(trend)
                    .min(self.right.opening(track, trend))
            });
        let headway = if v >= 2. { 2. } else { 2.75 };
        track.distance + v * if v > 0. { 3. } else { 10. } >= (ego.max(0.) * headway).max(25.)
    }

    pub(super) fn left_margin(&self, t: &Track) -> f64 {
        let (Some((stamp, _)), Some(clear), Some(trend), Some(&(start, _, speed))) = (
            self.last,
            self.left_clear,
            self.left.trend(t),
            self.left.samples.front(),
        ) else {
            return 0.;
        };
        if stamp - clear < LEFT_BSD_CLEAR_S
            || stamp - start < OPENING_PROJECTION_S
            || t.relative < speed + 0.5
            || self.left.opening(t, trend) <= 0.
        {
            return 0.;
        }
        trend.min(t.relative) * OPENING_PROJECTION_S
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radar_track(id: i32, distance: f64, relative: f64) -> Track {
        Track {
            distance,
            relative,
            path: -3.0,
            y: -3.0,
            radar: true,
            radar_track_id: id,
            cut_in: false,
        }
    }

    fn tick(traffic: &mut Traffic, input: &mut Input, road: &mut Road, frame: u64) {
        road.md_mono_time = 1_000_000_000 + frame * 50_000_000;
        road.radar_valid = true;
        input.car.can_valid = true;
        input.indicator.assistant_valid = true;
        input.indicator.now = road.md_mono_time as f64 * 1e-9;
        traffic.update(input, road, true);
    }

    #[test]
    fn duplicate_stamp_skips_ingestion_but_clears_left_bsd_clear_timer() {
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road::default();
        r.tracks[0].push(radar_track(1, 30., 1.));
        for frame in 0..=150 {
            let tr = &mut r.tracks[0][0];
            tr.distance = 30. + frame as f64 * 0.10;
            tr.relative = 1. + frame as f64 * 0.015;
            tick(&mut t, &mut i, &mut r, frame);
        }
        assert!(t.left_margin(&r.tracks[0][0]) > 0.);
        let samples_before = t.left.samples.len();

        // Same radar stamp, receipt advances by 50 ms (< 0.2 s), OEM BSD lights up.
        i.indicator.now += 0.05;
        r.oem_blind[0] = true;
        t.update(&i, &r, true);
        assert_eq!(t.left.samples.len(), samples_before);
        assert!(t.left_clear.is_none());
        assert_eq!(t.left_margin(&r.tracks[0][0]), 0.);

        // Vision BSD on a duplicate stamp also clears left_clear.
        r.oem_blind[0] = false;
        tick(&mut t, &mut i, &mut r, 151);
        assert!(t.left_clear.is_some());
        i.indicator.now += 0.05;
        r.vision_blind[0] = true;
        t.update(&i, &r, true);
        assert!(t.left_clear.is_none());
    }

    #[test]
    fn repeats_do_not_count_and_a_dropped_closing_neighbor_holds_for_two_seconds() {
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road::default();
        r.tracks[1].push(radar_track(8, 30., -4.));
        tick(&mut t, &mut i, &mut r, 0);
        // Duplicate stamp does not add a second sample or clear `changed`.
        i.indicator.now += 0.05;
        t.update(&i, &r, true);
        assert_eq!(t.right.samples.len(), 1);
        assert!(t.changed);

        tick(&mut t, &mut i, &mut r, 1);
        assert!(!t.changed);

        // Dropping a closing track (d=30 > 5, 30 + (-4)*10 < 0) holds for 2.0 s (40 frames).
        r.tracks[1].clear();
        for frame in 2..42 {
            tick(&mut t, &mut i, &mut r, frame);
            assert!(t.changed, "frame={frame}");
        }
        tick(&mut t, &mut i, &mut r, 42);
        assert!(!t.changed);

        // Dropping a track at >= 100 m (not closing) does not mark right_changed.
        r.tracks[1].push(radar_track(9, 105., 0.5));
        tick(&mut t, &mut i, &mut r, 43);
        assert!(!t.changed);
        tick(&mut t, &mut i, &mut r, 44);
        assert!(!t.changed);
        r.tracks[1].clear();
        tick(&mut t, &mut i, &mut r, 45);
        assert!(!t.changed);
    }

    #[test]
    fn closer_vision_only_track_clears_radar_history_while_cut_in_is_excluded() {
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road::default();
        r.tracks[0].push(radar_track(4, 40., 2.));
        for frame in 0..=25 {
            r.tracks[0][0].distance = 40. + frame as f64 * 0.1;
            tick(&mut t, &mut i, &mut r, frame);
        }
        assert!(t.left.samples.len() > 20);

        // Closer cut-in track is ignored: radar track history stays intact.
        let mut cut_in = radar_track(99, 15., -2.);
        cut_in.cut_in = true;
        r.tracks[0].push(cut_in);
        r.tracks[0][0].distance = 40. + 26. * 0.1;
        tick(&mut t, &mut i, &mut r, 26);
        assert_eq!(t.left.id, Some(4));
        assert!(t.left.samples.len() > 20);
        // Cut-in track never gets trend/opening credit even if it shares a track ID.
        let mut same_id_cut_in = r.tracks[0][0];
        same_id_cut_in.cut_in = true;
        assert_eq!(t.left.trend(&same_id_cut_in), None);

        // Closer vision-only track (non-cut-in) wins nearest selection and clears history.
        r.tracks[0].pop();
        r.tracks[0].push(Track {
            distance: 20.,
            relative: 0.,
            path: 2.5,
            y: 2.5,
            radar: false,
            radar_track_id: -1,
            cut_in: false,
        });
        tick(&mut t, &mut i, &mut r, 27);
        assert!(t.left.samples.is_empty());
        assert_eq!(t.left.id, None);
    }

    #[test]
    fn left_opening_margin_full_accept_and_reject_matrix() {
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road::default();
        r.tracks[0].push(radar_track(1, 30., 1.));
        // Build 7.5 s (150 frames) of steady opening with growing vRel.
        for frame in 0..=150 {
            let tr = &mut r.tracks[0][0];
            tr.distance = 30. + frame as f64 * 0.10;
            tr.relative = 1.0 + frame as f64 * 0.015;
            tick(&mut t, &mut i, &mut r, frame);
        }
        let cur = r.tracks[0][0];
        let margin = t.left_margin(&cur);
        // trend is 2.0 m/s, cur.relative is 3.25 m/s -> min(2.0, 3.25) * 2.5 = 5.0
        assert!((margin - 5.0).abs() < 1e-6, "margin={margin}");

        // Reject when query track distance jumps >= 1.0 m from last sample.
        let mut far = cur;
        far.distance += 1.0;
        assert_eq!(t.left_margin(&far), 0.);

        // Reject when vRel has not grown by >= 0.5 m/s over the start of the window.
        let mut flat = cur;
        flat.relative = t.left.samples.front().unwrap().2 + 0.49;
        assert_eq!(t.left_margin(&flat), 0.);

        // Reject when any sample in the 3 s window had vRel <= 0 (opening <= 0),
        // without triggering a continuity jump.
        let mut t_dip = Traffic::default();
        let mut r_dip = Road::default();
        r_dip.tracks[0].push(radar_track(2, 30., 0.));
        for frame in 0..=150 {
            let tr = &mut r_dip.tracks[0][0];
            tr.distance = 30. + frame as f64 * 0.05;
            tr.relative = if frame <= 100 {
                0.0
            } else {
                (frame - 100) as f64 * 0.04
            };
            tick(&mut t_dip, &mut i, &mut r_dip, frame);
        }
        assert_eq!(t_dip.left.samples.len(), 61);
        assert_eq!(t_dip.left_margin(&r_dip.tracks[0][0]), 0.);

        // Reject before 7.0 s BSD-clear hold elapses, then accept once 7.0 s passes.
        let mut t_bsd = Traffic::default();
        let mut r_bsd = Road::default();
        r_bsd.tracks[0].push(radar_track(3, 30., 1.));
        for frame in 0..=139 {
            let tr = &mut r_bsd.tracks[0][0];
            tr.distance = 30. + frame as f64 * 0.10;
            tr.relative = 1.0 + frame as f64 * 0.015;
            tick(&mut t_bsd, &mut i, &mut r_bsd, frame);
        }
        assert_eq!(t_bsd.left_margin(&r_bsd.tracks[0][0]), 0.);
        let tr = &mut r_bsd.tracks[0][0];
        tr.distance = 30. + 140. * 0.10;
        tr.relative = 1.0 + 140. * 0.015;
        tick(&mut t_bsd, &mut i, &mut r_bsd, 140);
        assert!(t_bsd.left_margin(&r_bsd.tracks[0][0]) > 0.);

        // Reject when track history < 2.5 s even after 7.0 s BSD-clear.
        r_bsd.tracks[0][0].radar_track_id = 4;
        for frame in 141..=190 {
            let tr = &mut r_bsd.tracks[0][0];
            tr.distance = 30. + (frame - 141) as f64 * 0.10;
            tr.relative = 1.0 + (frame - 141) as f64 * 0.02;
            tick(&mut t_bsd, &mut i, &mut r_bsd, frame);
        }
        assert_eq!(t_bsd.left_margin(&r_bsd.tracks[0][0]), 0.);
        let tr = &mut r_bsd.tracks[0][0];
        tr.distance = 30. + 50. * 0.10;
        tr.relative = 1.0 + 50. * 0.02;
        tick(&mut t_bsd, &mut i, &mut r_bsd, 191);
        assert!(t_bsd.left_margin(&r_bsd.tracks[0][0]) > 0.);
    }

    #[test]
    fn right_gap_cross_checks_trend_and_switches_headway_at_two_mps() {
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road::default();
        let ego = 30.; // 2.0 s -> 60 m, 2.75 s -> 82.5 m

        // Opening >= 2.0 m/s consistently: uses 2.0 s headway (60 m) + 3 s projection.
        r.tracks[1].push(radar_track(10, 50., 2.5));
        for frame in 0..=25 {
            r.tracks[1][0].distance = 50. + frame as f64 * 0.125; // trend = 2.5 m/s
            r.tracks[1][0].relative = 2.5;
            tick(&mut t, &mut i, &mut r, frame);
        }
        // d = 53.125, v = 2.5 -> 53.125 + 7.5 = 60.625 >= 60.0 -> clear!
        assert!(t.right_gap(&r.tracks[1][0], ego));

        // Same distance as cut-in (no trend credit): falls back to min(v, 0) & 2.75 s (82.5 m).
        let mut cut = r.tracks[1][0];
        cut.cut_in = true;
        assert!(!t.right_gap(&cut, ego));

        // Opening < 2.0 m/s (1.5 m/s): stays on 2.75 s headway (82.5 m).
        let mut t_slow = Traffic::default();
        let mut r_slow = Road::default();
        r_slow.tracks[1].push(radar_track(11, 70., 1.5));
        for frame in 0..=25 {
            r_slow.tracks[1][0].distance = 70. + frame as f64 * 0.075; // trend = 1.5 m/s
            r_slow.tracks[1][0].relative = 1.5;
            tick(&mut t_slow, &mut i, &mut r_slow, frame);
        }
        // d = 71.875 + 4.5 = 76.375 < 82.5 -> blocked!
        assert!(!t_slow.right_gap(&r_slow.tracks[1][0], ego));
        r_slow.tracks[1][0].distance = 78.5;
        // Outside 1.0 m match tolerance -> falls back to 0.0 -> 78.5 < 82.5 -> blocked!
        assert!(!t_slow.right_gap(&r_slow.tracks[1][0], ego));

        // Negative trend overrides positive Doppler immediately.
        let mut t_close = Traffic::default();
        let mut r_close = Road::default();
        r_close.tracks[1].push(radar_track(12, 95., -1.5));
        for frame in 0..=25 {
            r_close.tracks[1][0].distance = 95. - frame as f64 * 0.075; // trend = -1.5 m/s
            r_close.tracks[1][0].relative = -1.5;
            tick(&mut t_close, &mut i, &mut r_close, frame);
        }
        let mut bogus_doppler = r_close.tracks[1][0];
        bogus_doppler.relative = 0.2;
        // trend is -1.5, so v = -1.5 -> 93.125 + (-1.5)*10 = 78.125 < 82.5 -> blocked!
        assert!(!t_close.right_gap(&bogus_doppler, ego));
    }

    #[test]
    fn changed_after_cancel_left_and_right_matrices_and_discontinuity_reset() {
        // Left cancel with known lead: slot change at same range does not release;
        // new closing lead > range + 8 m does release unless left_blindspot is set.
        let mut t = Traffic::default();
        let mut i = Input::default();
        let mut r = Road {
            lead: true,
            radar: true,
            id: 2,
            distance: 20.,
            relative: -1.,
            ..Default::default()
        };
        tick(&mut t, &mut i, &mut r, 0);
        t.record(1);
        r.id = 3;
        for f in 1..=25 {
            r.distance = 20. - f as f64 * 0.05;
            tick(&mut t, &mut i, &mut r, f);
        }
        assert_eq!(t.changed_after_cancel(&i, &r), None);

        r.id = 4;
        for f in 26..=48 {
            r.distance = 50. - (f - 26) as f64 * 0.05;
            tick(&mut t, &mut i, &mut r, f);
        }
        i.car.left_blindspot = true;
        assert_eq!(t.changed_after_cancel(&i, &r), None);
        i.car.left_blindspot = false;
        assert_eq!(t.changed_after_cancel(&i, &r), Some(1));

        // Left cancel with unknown lead (no radar lead at cancel time): requires 2 s missing lead.
        let mut t_unk = Traffic::default();
        let mut r_unk = Road::default();
        tick(&mut t_unk, &mut i, &mut r_unk, 0);
        t_unk.record(1);
        for f in 1..=39 {
            tick(&mut t_unk, &mut i, &mut r_unk, f);
        }
        // Only 1.95 s missing so far; acquiring closing lead is not yet enough.
        r_unk.lead = true;
        r_unk.radar = true;
        r_unk.id = 7;
        r_unk.relative = -1.;
        for f in 40..=62 {
            r_unk.distance = 35. - (f - 40) as f64 * 0.05;
            tick(&mut t_unk, &mut i, &mut r_unk, f);
        }
        assert_eq!(t_unk.changed_after_cancel(&i, &r_unk), None);

        // Now lose lead for >= 2.0 s (41 frames -> 2.0 s elapsed between first and last missing).
        r_unk.lead = false;
        for f in 63..=103 {
            tick(&mut t_unk, &mut i, &mut r_unk, f);
        }
        r_unk.lead = true;
        r_unk.radar = true;
        r_unk.id = 8;
        r_unk.relative = -1.;
        for f in 104..=126 {
            r_unk.distance = 35. - (f - 104) as f64 * 0.05;
            tick(&mut t_unk, &mut i, &mut r_unk, f);
        }
        assert_eq!(t_unk.changed_after_cancel(&i, &r_unk), Some(1));

        // Right cancel: needs closing trend < -1.0 at d <= 5.0, then OEM BSD within 5 s,
        // then clear right lane and rear inputs available.
        let mut t_r = Traffic::default();
        let mut r_r = Road {
            rear_available: true,
            ..Default::default()
        };
        r_r.tracks[1].push(radar_track(20, 8.0, -2.0));
        tick(&mut t_r, &mut i, &mut r_r, 0);
        t_r.record(2);
        for f in 1..=25 {
            r_r.tracks[1][0].distance = 8.0 - f as f64 * 0.15; // reaches 4.25 m, trend = -3.0 m/s
            r_r.tracks[1][0].relative = -3.0;
            tick(&mut t_r, &mut i, &mut r_r, f);
        }
        // Track disappears without OEM BSD yet -> not ready.
        r_r.tracks[1].clear();
        tick(&mut t_r, &mut i, &mut r_r, 26);
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), None);
        // OEM BSD lights within 5 s of passing, then clears.
        r_r.oem_blind[1] = true;
        tick(&mut t_r, &mut i, &mut r_r, 27);
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), None);
        r_r.oem_blind[1] = false;
        tick(&mut t_r, &mut i, &mut r_r, 28);
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), Some(2));

        // Blocking flags prevent release.
        r_r.rear_block[1] = true;
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), None);
        r_r.rear_block[1] = false;
        r_r.rear_available = false;
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), None);
        r_r.rear_available = true;

        // Discontinuity (>= 0.2 s gap) resets traffic including cancellation, while ingesting sample 1.
        r_r.tracks[1].push(radar_track(21, 30., 0.));
        tick(&mut t_r, &mut i, &mut r_r, 33); // +250 ms gap
        assert_eq!(t_r.changed_after_cancel(&i, &r_r), None);
        assert_eq!(t_r.right.samples.len(), 1);
        assert!(t_r.changed);

        // Validity failure resets everything.
        t.update(&i, &r, false);
        assert_eq!(t.changed_after_cancel(&i, &r), None);
        assert!(t.last.is_none());
    }
}
