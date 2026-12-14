use super::super::profile::Segment;
use super::*;
#[derive(Clone, Copy)]
struct Zone {
    start: f64,
    end: f64,
    kind: u8,
    side: u8,
    lane: u8,
    taper: bool,
}
#[derive(Default)]
pub(super) struct Junctions {
    zones: Vec<Zone>,
    exits: Vec<Zone>,
    route: Option<(u8, u8)>,
    segment: u64,
    reset: u64,
    observed: [u64; 2],
}
impl Junctions {
    fn add(&mut self, mut z: Zone, length: f64) {
        if z.kind == 1 {
            let point = Zone {
                end: z.start + length,
                ..z
            };
            if let Some(p) = self
                .exits
                .iter_mut()
                .find(|p| p.taper == z.taper && (p.start - z.start).abs() < 60.)
            {
                *p = Zone {
                    side: if z.side == 0 { p.side } else { z.side },
                    ..point
                };
            } else {
                self.exits.push(point);
                self.exits.sort_by(|a, b| a.start.total_cmp(&b.start));
                self.exits.truncate(16);
            }
        }
        let near = |a: &Zone, b: &Zone| a.kind == b.kind && (a.start - b.start).abs() <= 350.;
        if z.taper {
            if let Some(stub) = self
                .zones
                .iter()
                .filter(|p| !p.taper && p.side != 0 && near(p, &z))
                .min_by(|a, b| {
                    (a.start - z.start)
                        .abs()
                        .total_cmp(&(b.start - z.start).abs())
                })
            {
                z.side = stub.side;
            }
            self.zones.retain(|p| p.taper || !near(p, &z));
        } else if let Some(taper) = self
            .zones
            .iter_mut()
            .filter(|p| p.taper && near(p, &z))
            .min_by(|a, b| {
                (a.start - z.start)
                    .abs()
                    .total_cmp(&(b.start - z.start).abs())
            })
        {
            if z.side != 0 {
                taper.side = z.side
            }
            return;
        }
        if let Some(old) = self
            .zones
            .iter_mut()
            .find(|p| p.kind == z.kind && p.taper == z.taper && (p.start - z.start).abs() <= 50.)
        {
            if z.taper {
                z.end = z.end.max(old.end)
            }
            if z.lane == 0 {
                z.lane = old.lane
            }
            if z.side == 0 {
                z.side = old.side
            }
            *old = z;
        } else {
            self.zones.push(z);
            self.zones.sort_by(|a, b| a.start.total_cmp(&b.start));
            self.zones.truncate(16);
        }
    }
    pub(super) fn update(
        &mut self,
        inputs: &Inputs,
        nav: &Input<'_>,
        link: u8,
        fork: u8,
        odom: f64,
        mut out: car_state::Builder<'_>,
    ) -> Result<(), Error> {
        if let Some(v) = nav.segment.filter(|_| nav.segment_timestamp > self.segment) {
            let seg = Segment::decode(v)?;
            if !(1..=8).all(|i| v.get(format!("BYTE_{i}").as_str()) == Some(&255.)) {
                self.segment = nav.segment_timestamp;
                let next = (seg.route <= 1 && !matches!(seg.path, 0 | 63))
                    .then_some((seg.route, seg.path));
                if next != self.route || next.is_none() {
                    self.zones.clear();
                    self.exits.clear();
                }
                self.route = next;
                if next.is_none() {
                    self.reset = self.segment
                }
            }
        }
        if self.route.is_some() && nav.last_update.saturating_sub(self.segment) > 600_000_000_000 {
            self.route = None;
            self.zones.clear();
            self.exits.clear();
        }
        for (i, (addr, name, size)) in [
            (0x94, "CANFD_NAVI_PROSHORT_094", 32),
            (0x9a, "CANFD_NAVI_STUB_09A", 24),
        ]
        .into_iter()
        .enumerate()
        {
            let stamp = inputs.captured_stamp(if i == 0 { "navi_proshort" } else { "navi_stub" });
            if stamp <= self.observed[i]
                || stamp <= self.reset
                || inputs.pt.raw.get(&addr).map(Vec::len) != Some(size)
            {
                continue;
            }
            self.observed[i] = stamp;
            let v = inputs.values(Channel::Pt, name)?;
            let (path, offset, kind, side, length, lane) = if i == 0 {
                let kind = get(&v, "PROSHORT_VALUE_0")? as u16;
                if get(&v, "PROSHORT_PROFILE_TYPE")? != 16. || !matches!(kind, 1 | 2) {
                    continue;
                }
                let l = get(&v, "PROSHORT_DISTANCE")?;
                let lane = (get(&v, "PROSHORT_VALUE_1")? as u16) >> 1;
                (
                    get(&v, "PROSHORT_PATH_INDEX")?,
                    get(&v, "PROSHORT_OFFSET")?,
                    kind as u8,
                    0,
                    if l < 1023. { l } else { 0. },
                    u8::try_from(lane).unwrap_or(0),
                )
            } else {
                let kind = match get(&v, "STUB_BRANCH_TYPE")? as u8 {
                    0x49 => 1,
                    1 => 2,
                    _ => continue,
                };
                let a = get(&v, "STUB_TURN_ANGLE")?;
                (
                    get(&v, "STUB_PATH_INDEX")?,
                    get(&v, "STUB_OFFSET")?,
                    kind,
                    if a > 0. {
                        2
                    } else if a < 0. {
                        1
                    } else {
                        0
                    },
                    0.,
                    0,
                )
            };
            if offset > 2500. || self.route.is_some_and(|(_, p)| p != path as u8) {
                continue;
            }
            self.add(
                Zone {
                    start: odom + offset,
                    end: odom + offset + if i == 1 { 30. } else { length },
                    kind,
                    side,
                    lane,
                    taper: i == 0,
                },
                length,
            );
        }
        self.exits.retain(|p| p.end >= odom - 60.);
        self.zones.retain(|p| p.end >= odom);
        let mut exits = out
            .reborrow()
            .init_vehicle_navi_exit_points(self.exits.len() as u32);
        for (i, p) in self.exits.iter().enumerate() {
            let mut e = exits.reborrow().get(i as u32);
            e.set_source(if p.taper { 2 } else { 1 });
            e.set_side(p.side);
            e.set_distance((p.start - odom) as f32);
            e.set_length((p.end - p.start) as f32);
        }
        if (1..=3).contains(&link) {
            out.set_vehicle_navi_frw_info(fork);
            if let Some(z) = self
                .zones
                .iter()
                .filter(|p| self.route.is_some() && p.start <= odom + 600.)
                .min_by(|a, b| {
                    (a.start - odom)
                        .max(0.)
                        .total_cmp(&(b.start - odom).max(0.))
                        .then_with(|| b.taper.cmp(&a.taper))
                })
            {
                out.set_vehicle_navi_junction_type(z.kind);
                out.set_vehicle_navi_junction_side(z.side);
                out.set_vehicle_navi_junction_distance((z.start - odom).max(0.) as f32);
                out.set_vehicle_navi_junction_lane(z.lane);
            } else if (1..=4).contains(&fork) {
                out.set_vehicle_navi_junction_type(1);
                out.set_vehicle_navi_junction_distance(500.);
            }
        }
        Ok(())
    }
}
