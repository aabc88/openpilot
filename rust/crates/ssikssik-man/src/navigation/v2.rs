use super::NavigationRuntime;
use crate::sources::{Control, Instruction, Lifecycle, SafetyItem, Snapshot, Source};
use serde::{Deserialize, Serialize};

pub const NAVI_TIMEOUT_S: f64 = 2.0;
pub const ROAD_TIMEOUT_S: f64 = 10.0;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Meta {
    pub present: bool,
    pub sequence: u64,
    pub received_mono_time_nanos: u64,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Guidance {
    pub meta: Meta,
    pub distance_m: i64,
    pub turn_type: i64,
    pub main_text: String,
    pub near_direction: String,
    pub far_direction: String,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Vehicle {
    pub meta: Meta,
    pub latitude: f64,
    pub longitude: f64,
    pub heading_deg: f64,
    pub speed_kph: f64,
    pub road_name: String,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Route {
    pub meta: Meta,
    pub remaining_distance_m: i64,
    pub remaining_time_sec: i64,
    pub polyline: Vec<Coordinate>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Coordinate {
    pub latitude: f64,
    pub longitude: f64,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub meta: Meta,
    pub off_route: bool,
    pub guidance_active: bool,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Lane {
    pub meta: Meta,
    pub road_category: i64,
    pub road_category_valid: bool,
    /// TMAP lane guidance: visible, lane count, the car's lane from the left
    /// (1-based, -1 unknown), distance to the guided point and per-lane
    /// `available` flags (non-zero = the lane keeps to the route).
    pub visible: bool,
    pub count: i64,
    pub current_lane: i64,
    pub distance_m: i64,
    pub turn_info: Vec<i64>,
    pub etc_info: Vec<i64>,
    pub available: Vec<i64>,
}

#[derive(Clone, Debug)]
pub struct V2GuidanceLanes {
    pub schema_version: i64,
    pub connected: bool,
    pub session_id: String,
    pub snapshot_sequence: u64,
    pub off_route: bool,
    pub guidance_active: bool,
    pub guidance_current: Guidance,
    pub lane_current: Lane,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Traffic {
    pub meta: Meta,
    pub visible: bool,
    pub distance_m: i64,
    pub source: String,
    pub red_valid: bool,
    pub red_on: bool,
    pub red_remain_sec: i64,
    pub left_valid: bool,
    pub left_on: bool,
    pub left_remain_sec: i64,
    pub green_valid: bool,
    pub green_on: bool,
    pub green_remain_sec: i64,
    pub right_valid: bool,
    pub right_on: bool,
    pub right_remain_sec: i64,
    pub uturn_valid: bool,
    pub uturn_on: bool,
    pub uturn_remain_sec: i64,
    pub ui_counter_valid: bool,
    pub ui_counter_remain_sec: i64,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Speed {
    pub meta: Meta,
    pub road_limit_valid: bool,
    pub road_limit_kph: i64,
    pub sdi_present: bool,
    pub sdi_type: i64,
    pub sdi_distance_m: i64,
    pub sdi_speed_limit_kph: i64,
    pub sdi_section_type: i64,
    pub sdi_block_type: i64,
    pub sdi_block_speed_kph: i64,
    pub sdi_block_distance_m: i64,
    pub secondary_sdi_present: bool,
    pub secondary_sdi_type: i64,
    pub secondary_sdi_distance_m: i64,
    pub secondary_sdi_speed_limit_kph: i64,
    pub secondary_sdi_section_type: i64,
    pub secondary_sdi_block_type: i64,
    pub secondary_sdi_block_speed_kph: i64,
    pub secondary_sdi_block_distance_m: i64,
    pub section_present: bool,
    pub section_active: bool,
    pub section_suspended: bool,
    pub section_off_route: bool,
    pub section_speed_limit_kph: i64,
    pub section_remaining_distance_m: f64,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Payload {
    pub schema_version: i64,
    pub connected: bool,
    pub session_id: String,
    pub guidance_current: Guidance,
    pub guidance_next: Guidance,
    pub vehicle: Vehicle,
    pub speed: Speed,
    pub route: Route,
    pub navigation_status: Status,
    pub lane_current: Lane,
    pub traffic_signal: Traffic,
}

fn number(value: i64) -> f64 {
    num_traits::ToPrimitive::to_f64(&value).unwrap_or(0.)
}
fn receipt(meta: &Meta, previous: Option<&(u64, f64)>, now: f64) -> f64 {
    if meta.received_mono_time_nanos > 0 {
        num_traits::ToPrimitive::to_f64(&meta.received_mono_time_nanos).unwrap_or(0.) / 1e9
    } else {
        previous
            .filter(|p| p.0 == meta.sequence)
            .map_or(now, |p| p.1)
    }
}

impl NavigationRuntime {
    /// Use the lane item's receipt, not the time of the last app heartbeat.
    pub fn lane_for(&self, view: &super::Projected, now: f64) -> Option<&Lane> {
        let owner = view.selection.snapshot.as_ref()?;
        let (received, lane) = self.v2_lane.as_ref()?;
        (owner.source == Source::CarrotNaviV2
            && owner.session_id == self.v2_session
            && !owner.control.off_route
            && (0. ..=3.).contains(&(now - received)))
        .then_some(lane)
    }

    /// Exact parity with `signal_road_policy.navi_motorway`:
    /// `Some(true/false)` only when carrotNavi has an explicit, fresh road category.
    pub fn navi_motorway(
        &self,
        view: &super::Projected,
        v2_alive: bool,
        v2_recv_time: f64,
        now: f64,
    ) -> Option<bool> {
        let owner = view.selection.snapshot.as_ref()?;
        if owner.source != Source::CarrotNaviV2 {
            return None;
        }
        if !v2_alive
            || !now.is_finite()
            || !v2_recv_time.is_finite()
            || !(0. ..=NAVI_TIMEOUT_S).contains(&(now - v2_recv_time))
        {
            return None;
        }
        let state = self.v2_state.as_ref()?;
        if state.schema_version != 1
            || !state.connected
            || state.session_id.is_empty()
            || state.session_id != owner.session_id
            || state.snapshot_sequence != owner.sequence
            || state.off_route
        {
            return None;
        }
        let lane = &state.lane_current;
        if !lane.meta.present
            || !lane.road_category_valid
            || lane.meta.received_mono_time_nanos == 0
        {
            return None;
        }
        let received = lane.meta.received_mono_time_nanos as f64 / 1e9;
        if !(0. ..=ROAD_TIMEOUT_S).contains(&(now - received)) {
            return None;
        }
        Some(matches!(lane.road_category, 0 | 1))
    }

    /// Exact parity with `ssikssik_navi_control.atc_recommended_lanes`:
    /// Match the visible 7714 lane strip to the current maneuver, never to the next one.
    #[allow(clippy::too_many_arguments)]
    pub fn atc_recommended_lanes(
        &self,
        view: &super::Projected,
        v2_alive: bool,
        v2_recv_time: f64,
        now: f64,
        turn_type: i64,
        turn_info: i64,
        distance: f64,
    ) -> (u8, u16) {
        let Some(owner) = view.selection.snapshot.as_ref() else {
            return (0, 0);
        };
        if owner.source != Source::CarrotNaviV2
            || owner.session_id.is_empty()
            || owner.control.off_route
            || !owner.control.current.present
            || owner.control.current.turn_type != turn_type
            || !matches!(turn_info, 1..=4)
            || !distance.is_finite()
            || distance <= 0.
        {
            return (0, 0);
        }
        if !v2_alive
            || !now.is_finite()
            || !v2_recv_time.is_finite()
            || !(0. ..=NAVI_TIMEOUT_S).contains(&(now - v2_recv_time))
        {
            return (0, 0);
        }
        let Some(state) = self.v2_state.as_ref() else {
            return (0, 0);
        };
        if state.schema_version != 1
            || !state.connected
            || state.session_id != owner.session_id
            || state.snapshot_sequence != owner.sequence
            || !state.guidance_active
            || state.off_route
        {
            return (0, 0);
        }
        let lane = &state.lane_current;
        let cue = &state.guidance_current;
        if !lane.meta.present
            || !lane.visible
            || !cue.meta.present
            || !self
                .v2_items
                .get("guidanceCurrent")
                .is_some_and(|(seq, _)| *seq == cue.meta.sequence)
            || cue.turn_type != turn_type
        {
            return (0, 0);
        }
        if lane.meta.received_mono_time_nanos == 0 || cue.meta.received_mono_time_nanos == 0 {
            return (0, 0);
        }
        let lane_t = lane.meta.received_mono_time_nanos as f64 / 1e9;
        let cue_t = cue.meta.received_mono_time_nanos as f64 / 1e9;
        if !(0. ..=ROAD_TIMEOUT_S).contains(&(now - lane_t))
            || !(0. ..=ROAD_TIMEOUT_S).contains(&(now - cue_t))
            || (lane_t - cue_t).abs() > NAVI_TIMEOUT_S
        {
            return (0, 0);
        }
        if lane.distance_m.min(cue.distance_m) <= 0
            || lane.distance_m.abs_diff(cue.distance_m) > 25
            || ((lane.distance_m as f64) - distance).abs() > 25.
        {
            return (0, 0);
        }
        if !(2..=14).contains(&lane.count) {
            return (0, 0);
        }
        let count = lane.count as usize;
        if lane.turn_info.len() != count
            || lane.available.len() != count
            || lane.etc_info.len() != count
        {
            return (0, 0);
        }
        let direction: i64 = if matches!(turn_info, 1 | 3) {
            0x06
        } else {
            0x30
        };
        let mut mask: u16 = 0;
        for index in 0..count {
            let turn = lane.turn_info[index];
            let available = lane.available[index];
            let flags = lane.etc_info[index];
            if !(0..=0x3f).contains(&turn)
                || !(0..=0x3f).contains(&available)
                || (available & !turn) != 0
                || !(0..=0xff).contains(&flags)
            {
                return (0, 0);
            }
            if (flags & 0x80) != 0 {
                if (available & direction) == 0 {
                    return (0, 0);
                }
                mask |= 1u16 << index;
            }
        }
        if mask != 0 {
            (count as u8, mask)
        } else {
            (0, 0)
        }
    }

    pub fn v2_transport_lost(&mut self, now: f64) -> bool {
        self.v2_lane = None;
        self.v2_state = None;
        self.store
            .record_transport_loss(Source::CarrotNaviV2, &self.v2_session, now)
    }

    pub fn accept_v2(&mut self, payload: Payload, now: f64) -> bool {
        self.v2_lane = None;
        self.v2_state = None;
        if payload.schema_version != 1 || !payload.connected || payload.session_id.is_empty() {
            self.v2_transport_lost(now);
            return false;
        }
        let same_session = self.v2_session == payload.session_id;
        let items = [
            ("speed", &payload.speed.meta),
            ("guidanceCurrent", &payload.guidance_current.meta),
            ("guidanceNext", &payload.guidance_next.meta),
            ("vehicle", &payload.vehicle.meta),
            ("route", &payload.route.meta),
            ("trafficSignal", &payload.traffic_signal.meta),
            ("laneCurrent", &payload.lane_current.meta),
            ("navigationStatus", &payload.navigation_status.meta),
        ];
        let times = items.map(|(name, meta)| {
            let previous = self.v2_items.get(name).filter(|_| same_session);
            receipt(meta, previous, now)
        });
        if !now.is_finite() || times.iter().any(|t| !t.is_finite() || *t > now) {
            return false;
        }
        let session = (!same_session).then(|| payload.session_id.clone());
        let revisions = items.map(|(name, meta)| (name, meta.sequence));
        let sequence = self.v2_sequence + 1;
        let off_route =
            payload.navigation_status.meta.present && payload.navigation_status.off_route;
        let guidance_active =
            payload.navigation_status.meta.present && payload.navigation_status.guidance_active;
        let guidance = |g: Guidance, time: f64| {
            let present = g.meta.present && !off_route;
            Instruction {
                present,
                distance_m: if present {
                    number(g.distance_m.max(0))
                } else {
                    0.
                },
                turn_type: if present { g.turn_type } else { -1 },
                main_text: if present { g.main_text } else { String::new() },
                near_direction: if present {
                    g.near_direction
                } else {
                    String::new()
                },
                far_direction: if present {
                    g.far_direction
                } else {
                    String::new()
                },
                received_mono_s: present.then_some(time),
                ..Instruction::default()
            }
        };
        let s = &payload.speed;
        let safety = |secondary: bool| -> Option<SafetyItem> {
            let (present, kind, distance, speed, section, block, block_speed, block_distance) =
                if secondary {
                    (
                        s.secondary_sdi_present,
                        s.secondary_sdi_type,
                        s.secondary_sdi_distance_m,
                        s.secondary_sdi_speed_limit_kph,
                        s.secondary_sdi_section_type,
                        s.secondary_sdi_block_type,
                        s.secondary_sdi_block_speed_kph,
                        s.secondary_sdi_block_distance_m,
                    )
                } else {
                    (
                        s.sdi_present,
                        s.sdi_type,
                        s.sdi_distance_m,
                        s.sdi_speed_limit_kph,
                        s.sdi_section_type,
                        s.sdi_block_type,
                        s.sdi_block_speed_kph,
                        s.sdi_block_distance_m,
                    )
                };
            (s.meta.present && present && !off_route).then(|| SafetyItem {
                kind,
                distance_m: number(distance.max(0)),
                speed_limit_kph: number(speed.max(0)),
                received_mono_s: times[0],
                reason: if kind == 22 { "bump" } else { "cam" }.into(),
                section: false,
                section_type: section,
                block_type: block,
                block_speed_kph: number(block_speed.max(0)),
                block_distance_m: number(block_distance.max(0)),
                revision: None,
            })
        };
        let mut primary = safety(false);
        if s.meta.present
            && s.section_present
            && s.section_active
            && !s.section_suspended
            && !s.section_off_route
            && !off_route
            && s.section_speed_limit_kph > 0
        {
            let distance = s.section_remaining_distance_m.round_ties_even().max(0.);
            primary = Some(SafetyItem {
                kind: 4,
                distance_m: distance,
                speed_limit_kph: number(s.section_speed_limit_kph),
                received_mono_s: times[0],
                reason: "section".into(),
                section: true,
                section_type: 1,
                block_type: 2,
                block_speed_kph: number(s.section_speed_limit_kph),
                block_distance_m: distance,
                revision: None,
            });
        }
        let road = (s.meta.present
            && s.road_limit_valid
            && s.road_limit_kph > 0
            && s.road_limit_kph <= 200
            && s.road_limit_kph % 10 == 0)
            .then(|| number(s.road_limit_kph));
        let p = &payload.vehicle;
        let position = p.meta.present
            && (-90. ..=90.).contains(&p.latitude)
            && (-180. ..=180.).contains(&p.longitude);
        let t = &payload.traffic_signal;
        let visible = t.meta.present && t.visible;
        let lamps = [
            ("red", t.red_valid, t.red_on, t.red_remain_sec),
            ("left", t.left_valid, t.left_on, t.left_remain_sec),
            ("green", t.green_valid, t.green_on, t.green_remain_sec),
            ("right", t.right_valid, t.right_on, t.right_remain_sec),
            ("uturn", t.uturn_valid, t.uturn_on, t.uturn_remain_sec),
        ];
        let (lamp, remain) = lamps
            .into_iter()
            .find(|(_, valid, on, _)| visible && *valid && *on)
            .map_or(("", 0), |(name, _, _, remain)| {
                (
                    name,
                    if remain > 0 {
                        remain
                    } else if t.ui_counter_valid {
                        t.ui_counter_remain_sec.max(0)
                    } else {
                        0
                    },
                )
            });
        let saved_schema_version = payload.schema_version;
        let saved_connected = payload.connected;
        let saved_session_id = payload.session_id.clone();
        let saved_guidance_current = payload.guidance_current.clone();
        let c = Control {
            current: guidance(payload.guidance_current, times[1]),
            next: guidance(payload.guidance_next, times[2]),
            safety: primary,
            secondary_safety: safety(true),
            speed_present: s.meta.present,
            speed_received_mono_s: s.meta.present.then_some(times[0]),
            road_limit_kph: road,
            road_limit_received_mono_s: road.map(|_| times[0]),
            road_category: payload
                .lane_current
                .meta
                .present
                .then_some(payload.lane_current.road_category),
            road_category_received_mono_s: payload.lane_current.meta.present.then_some(times[6]),
            route_present: payload.route.meta.present,
            route_revision: Some(payload.route.meta.sequence),
            route_received_mono_s: payload.route.meta.present.then_some(times[4]),
            remaining_distance_m: if payload.route.meta.present {
                number(payload.route.remaining_distance_m.max(0))
            } else {
                0.
            },
            remaining_time_s: if payload.route.meta.present {
                number(payload.route.remaining_time_sec.max(0))
            } else {
                0.
            },
            route_points: if payload.route.meta.present {
                payload
                    .route
                    .polyline
                    .iter()
                    .take(256)
                    .filter(|p| {
                        (-90. ..=90.).contains(&p.latitude)
                            && (-180. ..=180.).contains(&p.longitude)
                    })
                    .map(|p| (p.latitude, p.longitude))
                    .collect()
            } else {
                Vec::new()
            },
            off_route,
            status_present: payload.navigation_status.meta.present,
            status_received_mono_s: payload.navigation_status.meta.present.then_some(times[7]),
            position_present: position,
            position_received_mono_s: position.then_some(times[3]),
            position_latitude: if position { p.latitude } else { 0. },
            position_longitude: if position { p.longitude } else { 0. },
            position_heading_deg: if position && p.heading_deg.is_finite() {
                p.heading_deg.rem_euclid(360.)
            } else {
                0.
            },
            position_speed_kph: if position && p.speed_kph.is_finite() {
                p.speed_kph.max(0.)
            } else {
                0.
            },
            position_road_name: if position {
                p.road_name.clone()
            } else {
                String::new()
            },
            traffic_present: t.meta.present,
            traffic_received_mono_s: t.meta.present.then_some(times[5]),
            traffic_visible: visible,
            traffic_distance_m: if t.meta.present {
                number(t.distance_m.max(0))
            } else {
                0.
            },
            traffic_source: if t.meta.present {
                t.source.clone()
            } else {
                String::new()
            },
            traffic_lamp: lamp.into(),
            traffic_remain_s: remain,
            ..Control::default()
        };
        let guiding = guidance_active
            || c.speed_present
            || c.current.present
            || c.next.present
            || c.route_present;
        if !self.accept(Snapshot {
            source: Source::CarrotNaviV2,
            session_id: payload.session_id,
            sequence,
            lifecycle: if guiding {
                Lifecycle::Guiding
            } else {
                Lifecycle::Idle
            },
            received_mono_s: now,
            activation_epoch: 0,
            control: c,
            owner_received_mono_s: None,
            original_json: None,
        }) {
            return false;
        }
        // Only an accepted snapshot may establish the receipt of an item.
        if let Some(session) = session {
            self.v2_items.clear();
            self.v2_session = session;
        }
        for ((name, revision), time) in revisions.into_iter().zip(times) {
            self.v2_items.insert(name, (revision, time));
        }
        self.v2_sequence = sequence;
        if !off_route && payload.lane_current.meta.present {
            self.v2_lane = Some((times[6], payload.lane_current.clone()));
        }
        self.v2_state = Some(V2GuidanceLanes {
            schema_version: saved_schema_version,
            connected: saved_connected,
            session_id: saved_session_id,
            snapshot_sequence: sequence,
            off_route,
            guidance_active,
            guidance_current: saved_guidance_current,
            lane_current: payload.lane_current,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{NavigationRuntime, Payload};

    fn guiding() -> Payload {
        let mut p = Payload {
            schema_version: 1,
            connected: true,
            session_id: "first".into(),
            ..Payload::default()
        };
        p.navigation_status.meta.present = true;
        p.navigation_status.guidance_active = true;
        p.lane_current.meta.present = true;
        p.lane_current.meta.sequence = 1;
        p.lane_current.visible = true;
        p
    }

    #[test]
    fn a_heartbeat_cannot_refresh_the_lane_or_restore_it_after_disconnect() {
        let mut nav = NavigationRuntime::default();
        let mut p = guiding();
        assert!(nav.accept_v2(p.clone(), 10.));
        let view = nav.select(10., None).unwrap();
        assert!(nav.lane_for(&view, 10.).is_some());
        assert!(nav.accept_v2(p.clone(), 14.));
        let view = nav.select(14., None).unwrap();
        assert!(nav.lane_for(&view, 14.).is_none());
        p.lane_current.meta.sequence += 1;
        assert!(nav.accept_v2(p.clone(), 15.));
        let view = nav.select(15., None).unwrap();
        assert!(nav.lane_for(&view, 15.).is_some());
        p.connected = false;
        assert!(!nav.accept_v2(p, 15.1));
        assert!(nav.lane_for(&view, 15.1).is_none());
    }

    #[test]
    fn rejected_session_cannot_refresh_the_original_lane() {
        let mut nav = NavigationRuntime::default();
        let p = guiding();
        assert!(nav.accept_v2(p.clone(), 10.));
        let mut old = p.clone();
        old.session_id = "older".into();
        assert!(!nav.accept_v2(old, 9.));
        assert!(nav.accept_v2(p, 14.));
        let view = nav.select(14., None).unwrap();
        assert!(view.selection.snapshot.is_some());
        assert!(nav.lane_for(&view, 14.).is_none());
    }

    #[test]
    fn route_sequence_tracks_the_coordinates_even_if_the_revision_is_reused() {
        use super::Coordinate;

        let mut nav = NavigationRuntime::default();
        let mut p = guiding();
        p.route.meta.present = true;
        p.route.meta.sequence = 9;
        p.route.polyline = vec![
            Coordinate {
                latitude: 37.,
                longitude: 127.,
            },
            Coordinate {
                latitude: 37.001,
                longitude: 127.,
            },
        ];
        assert!(nav.accept_v2(p.clone(), 10.));
        let first = nav.select(10., None).unwrap().sequences[4];
        assert!(nav.accept_v2(p.clone(), 10.5));
        assert_eq!(nav.select(10.5, None).unwrap().sequences[4], first);
        p.route.polyline[1].longitude = 127.001;
        assert!(nav.accept_v2(p, 11.));
        assert_eq!(nav.select(11., None).unwrap().sequences[4], first + 1);
    }

    #[test]
    fn stale_future_and_cross_session_lanes_are_unavailable() {
        let mut nav = NavigationRuntime::default();
        let mut p = guiding();
        p.lane_current.meta.received_mono_time_nanos = 1_000_000_000;
        assert!(nav.accept_v2(p.clone(), 10.));
        let first = nav.select(10., None).unwrap();
        assert!(nav.lane_for(&first, 10.).is_none());
        p.lane_current.meta.received_mono_time_nanos = 99_000_000_000;
        assert!(!nav.accept_v2(p.clone(), 11.));
        assert!(nav.lane_for(&first, 11.).is_none());
        p.session_id = "second".into();
        p.lane_current.meta.received_mono_time_nanos = 0;
        assert!(nav.accept_v2(p, 12.));
        let second = nav.select(12., None).unwrap();
        assert!(nav.lane_for(&first, 12.).is_none());
        assert!(nav.lane_for(&second, 12.).is_some());
    }

    fn lane_payload(now_s: f64) -> Payload {
        let nanos = (now_s * 1e9) as u64;
        let mut p = guiding();
        p.guidance_current.meta.present = true;
        p.guidance_current.meta.sequence = 7;
        p.guidance_current.meta.received_mono_time_nanos = nanos;
        p.guidance_current.distance_m = 180;
        p.guidance_current.turn_type = 101; // off ramp right -> turn_info 4
        p.lane_current.meta.received_mono_time_nanos = nanos;
        p.lane_current.road_category = 0;
        p.lane_current.road_category_valid = true;
        p.lane_current.distance_m = 185;
        p.lane_current.count = 4;
        p.lane_current.turn_info = vec![0x08, 0x08, 0x18, 0x10];
        p.lane_current.available = vec![0x08, 0x08, 0x10, 0x10];
        p.lane_current.etc_info = vec![0x00, 0x00, 0x80, 0x80];
        p
    }

    #[test]
    fn navi_motorway_checks_freshness_validity_and_heartbeat_isolation() {
        let mut nav = NavigationRuntime::default();
        let mut p = lane_payload(100.);
        assert!(nav.accept_v2(p.clone(), 100.));
        let view = nav.select(100., None).unwrap();
        assert_eq!(nav.navi_motorway(&view, true, 100., 100.), Some(true));
        // Road categories 0 & 1 are motorway; 2, 8, -1, 12 are non-motorway.
        for (cat, expected) in [(0, true), (1, true), (2, false), (8, false), (-1, false), (12, false)] {
            p.lane_current.road_category = cat;
            assert!(nav.accept_v2(p.clone(), 100.));
            let v = nav.select(100., None).unwrap();
            assert_eq!(nav.navi_motorway(&v, true, 100., 100.), Some(expected), "cat={cat}");
        }
        p.lane_current.road_category = 0;
        assert!(nav.accept_v2(p.clone(), 100.));
        let view = nav.select(100., None).unwrap();
        // Stale recv_time (> 2s), future recv_time, dead transport -> None.
        assert_eq!(nav.navi_motorway(&view, false, 100., 100.), None);
        assert_eq!(nav.navi_motorway(&view, true, 97.9, 100.), None);
        assert_eq!(nav.navi_motorway(&view, true, 100.1, 100.), None);
        // Heartbeat with unchanged received_mono_time_nanos cannot refresh past 10 s.
        assert!(nav.accept_v2(p.clone(), 110.5));
        let v_hb = nav.select(110.5, None).unwrap();
        assert_eq!(nav.navi_motorway(&v_hb, true, 110.5, 110.5), None);
        // road_category_valid=false, zero receipt, off_route, transport_lost -> None.
        let mut invalid = lane_payload(111.);
        invalid.lane_current.road_category_valid = false;
        assert!(nav.accept_v2(invalid, 111.));
        let v = nav.select(111., None).unwrap();
        assert_eq!(nav.navi_motorway(&v, true, 111., 111.), None);

        let mut zero_ts = lane_payload(112.);
        zero_ts.lane_current.meta.received_mono_time_nanos = 0;
        assert!(nav.accept_v2(zero_ts, 112.));
        let v = nav.select(112., None).unwrap();
        assert_eq!(nav.navi_motorway(&v, true, 112., 112.), None);

        let mut off = lane_payload(113.);
        off.navigation_status.off_route = true;
        assert!(nav.accept_v2(off, 113.));
        let v = nav.select(113., None).unwrap();
        assert_eq!(nav.navi_motorway(&v, true, 113., 113.), None);

        assert!(nav.accept_v2(lane_payload(114.), 114.));
        let v = nav.select(114., None).unwrap();
        assert_eq!(nav.navi_motorway(&v, true, 114., 114.), Some(true));
        nav.v2_transport_lost(114.1);
        assert_eq!(nav.navi_motorway(&v, true, 114.1, 114.1), None);
    }

    #[test]
    fn atc_recommended_lanes_validates_bits_counts_directions_and_freshness() {
        let mut nav = NavigationRuntime::default();
        let p = lane_payload(100.);
        assert!(nav.accept_v2(p.clone(), 100.));
        let view = nav.select(100., None).unwrap();
        // Right fork: lanes 2 & 3 (0-indexed) recommended -> bitmask 0b1100, count 4.
        assert_eq!(
            nav.atc_recommended_lanes(&view, true, 100., 100., 101, 4, 180.),
            (4, 0b1100)
        );
        // Left fork uses direction bits 0x06 (bit 0 = leftmost lane).
        let mut left = lane_payload(100.);
        left.guidance_current.turn_type = 102;
        left.lane_current.turn_info = vec![0x02, 0x06, 0x08, 0x08];
        left.lane_current.available = vec![0x02, 0x04, 0x08, 0x08];
        left.lane_current.etc_info = vec![0x80, 0x80, 0x00, 0x00];
        assert!(nav.accept_v2(left, 100.));
        let v_left = nav.select(100., None).unwrap();
        assert_eq!(
            nav.atc_recommended_lanes(&v_left, true, 100., 100., 102, 3, 180.),
            (4, 0b0011)
        );

        // Count bounds: 2 and 14 accepted; 1 and 15 rejected.
        for (count, ok) in [(1, false), (2, true), (14, true), (15, false)] {
            let mut c = lane_payload(100.);
            c.lane_current.count = count;
            c.lane_current.turn_info = vec![0x10; count as usize];
            c.lane_current.available = vec![0x10; count as usize];
            c.lane_current.etc_info = vec![0x80; count as usize];
            assert!(nav.accept_v2(c, 100.));
            let v = nav.select(100., None).unwrap();
            let got = nav.atc_recommended_lanes(&v, true, 100., 100., 101, 4, 180.);
            if ok {
                assert_eq!(got, (count as u8, (1u16 << count) - 1), "count={count}");
            } else {
                assert_eq!(got, (0, 0), "count={count}");
            }
        }

        // Malformed arrays, bit bounds, available outside turn, mismatched recommended direction -> (0, 0).
        for fault in [
            "short_etc",
            "turn_overflow",
            "avail_outside_turn",
            "flags_overflow",
            "wrong_direction_on_one_recommended_lane",
            "no_recommended_lane",
            "skewed_receipts",
            "distance_mismatch",
            "not_visible",
            "off_route",
            "guidance_inactive",
            "zero_stamp",
        ] {
            let mut bad = lane_payload(100.);
            match fault {
                "short_etc" => { bad.lane_current.etc_info.pop(); }
                "turn_overflow" => { bad.lane_current.turn_info[0] = 0x40; }
                "avail_outside_turn" => { bad.lane_current.available[0] = 0x10; }
                "flags_overflow" => { bad.lane_current.etc_info[0] = 0x100; }
                "wrong_direction_on_one_recommended_lane" => {
                    // Lane 3 is recommended (0x80) and right (0x10), but lane 0 is also 0x80 with only straight (0x08).
                    bad.lane_current.etc_info[0] = 0x80;
                }
                "no_recommended_lane" => { bad.lane_current.etc_info = vec![0; 4]; }
                "skewed_receipts" => {
                    bad.lane_current.meta.received_mono_time_nanos = 97_000_000_000;
                }
                "distance_mismatch" => { bad.lane_current.distance_m = 211; }
                "not_visible" => { bad.lane_current.visible = false; }
                "off_route" => { bad.navigation_status.off_route = true; }
                "guidance_inactive" => { bad.navigation_status.guidance_active = false; }
                "zero_stamp" => { bad.lane_current.meta.received_mono_time_nanos = 0; }
                _ => unreachable!(),
            }
            assert!(nav.accept_v2(bad, 100.), "fault={fault}");
            let v = nav.select(100., None).unwrap();
            assert_eq!(
                nav.atc_recommended_lanes(&v, true, 100., 100., 101, 4, 180.),
                (0, 0),
                "fault={fault}"
            );
        }

        // Stale heartbeat (> 10 s) and transport loss / recv timeout -> (0, 0).
        let fresh = lane_payload(100.);
        assert!(nav.accept_v2(fresh.clone(), 100.));
        let v = nav.select(100., None).unwrap();
        assert_eq!(nav.atc_recommended_lanes(&v, false, 100., 100., 101, 4, 180.), (0, 0));
        assert_eq!(nav.atc_recommended_lanes(&v, true, 97.5, 100., 101, 4, 180.), (0, 0));
        assert_eq!(nav.atc_recommended_lanes(&v, true, 100., 100., 101, 5, 180.), (0, 0));
        assert_eq!(nav.atc_recommended_lanes(&v, true, 100., 100., 101, 4, 0.), (0, 0));
        assert_eq!(nav.atc_recommended_lanes(&v, true, 100., 100., 101, 4, 150.), (0, 0));
        assert!(nav.accept_v2(fresh, 111.));
        let v_stale = nav.select(111., None).unwrap();
        assert_eq!(nav.atc_recommended_lanes(&v_stale, true, 111., 111., 101, 4, 180.), (0, 0));
    }
}
