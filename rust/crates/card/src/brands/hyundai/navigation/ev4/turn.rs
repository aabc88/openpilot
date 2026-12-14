use super::*;
#[derive(Default)]
pub(super) struct Turn {
    anchor: Option<(i8, u8, u32, bool)>,
    distance: f64,
    odometer: f64,
    carplay_key: Option<(u8, u32)>,
    stamp: u64,
    confirm_after: u64,
}

fn maneuver(icon: u8, dir: u8, carplay: bool, highway: bool) -> Option<i8> {
    Some(match icon {
        0x46 => 1,
        0x47 => {
            if highway {
                3
            } else {
                1
            }
        }
        0x60 | 0x69 if !carplay => 10,
        0x44 | 0x45 | 0x66 if carplay => 10,
        0x43 | 0x63 => 2,
        0x51 => {
            if highway {
                4
            } else {
                2
            }
        }
        0x2c if dir == 12 => {
            if highway {
                4
            } else {
                2
            }
        }
        0x41 => {
            if carplay {
                9
            } else {
                3
            }
        }
        0x42 => {
            if carplay && !highway {
                2
            } else {
                4
            }
        }
        0x93 | 0x95 | 0xa1 | 0xa4 | 0x11 => 4,
        0x0d => match dir {
            0 => 3,
            0x20..=0x2f => {
                if highway {
                    3
                } else {
                    1
                }
            }
            3 => 4,
            _ => 9,
        },
        0xb2 | 0x30 => 6,
        0x48 => {
            if highway {
                9
            } else {
                7
            }
        }
        0x70 | 0x72 => 8,
        0x2c | 0x2e | 0x4c | 0x54 | 0x58 | 0x5b | 0x73 | 0x77 | 0xb7 => 9,
        _ => return None,
    })
}

fn distance(raw: u32, scale: u8, decimal: u8) -> Option<u32> {
    if raw == 65535 {
        return None;
    }
    match scale {
        0 => Some(raw),
        1 if decimal < 10 => Some(raw * 1000 + u32::from(decimal) * 100),
        _ => None,
    }
}

impl Turn {
    pub(super) fn update(
        &mut self,
        inputs: &Inputs,
        link: u8,
        odom: f64,
        mut out: car_state::Builder<'_>,
    ) -> Result<(), Error> {
        out.set_vehicle_navi_turn_info(-1);
        let pt = &inputs.pt;
        if !inputs.captures.contains_key("navi_tbt")
            || !inputs.message_fresh(
                Channel::Pt,
                "CANFD_NAVI_TBT_2A3",
                24,
                pt.last_update,
                2_000_000_000,
            )
            || !pt
                .raw
                .get(&0x2a3)
                .is_some_and(|d| d[3..8] == [0; 5] && d[22..24] == [0; 2])
        {
            *self = Self::default();
            return Ok(());
        }
        let v = inputs.values(Channel::Pt, "CANFD_NAVI_TBT_2A3")?;
        let icon = get(&v, "TBT_DISPLAY_TYPE")? as u8;
        out.set_vehicle_navi_turn_display_type(icon);
        let raw = get(&v, "TBT_DISTANCE_TURN_POINT")? as u32;
        let scale = get(&v, "TBT_SCALE")? as u8;
        let carplay = get(&v, "TBT_SIDE_STREET")? == 65535.;
        let stamp = pt.states[&0x2a3]
            .timestamps
            .back()
            .copied()
            .unwrap_or_default();
        let key = (carplay && scale == 0 && raw <= 100 && !matches!(icon, 0 | 2 | 3 | 8 | 9))
            .then_some((icon, raw));
        if self.carplay_key != key {
            self.confirm_after = if key.is_some()
                && self.carplay_key.is_some_and(|(_, d)| d == raw)
                && stamp > self.stamp
                && stamp - self.stamp <= 2_000_000_000
            {
                stamp + 150_000_000
            } else {
                0
            };
            self.carplay_key = key;
        }
        self.stamp = stamp;
        let dist = distance(raw, scale, get(&v, "TBT_DIST_DECIMAL")? as u8);
        let turn = maneuver(
            icon,
            get(&v, "TBT_DIRECTION")? as u8,
            carplay,
            (1..=3).contains(&link),
        );
        let (Some(dist), Some(mut turn)) = (dist, turn) else {
            self.anchor = None;
            return Ok(());
        };
        if key.is_some() && stamp < self.confirm_after {
            self.anchor = None;
            return Ok(());
        }
        let prev = self.anchor.filter(|a| a.3 == carplay);
        if !carplay
            && icon == 0x43
            && dist <= 60
            && prev.is_some_and(|(info, i, d, _)| {
                info == 10
                    && ((matches!(i, 0x60 | 0x69) && d <= 35 && link == 6)
                        || (i == icon && dist < d + 20))
            })
        {
            turn = 10
        }
        let next = (turn, icon, dist, carplay);
        if prev != Some(next) {
            let stepped = prev.is_some_and(|(t, i, d, _)| t == turn && i == icon && d > dist);
            let bias = if carplay || !stepped {
                0.
            } else if dist >= 1000 {
                25.
            } else if dist >= 300 {
                (50. - 0.6 * f64::from(out.reborrow_as_reader().get_v_ego()).max(0.)).max(30.)
            } else if dist >= 10 {
                4.5
            } else {
                0.
            };
            self.anchor = Some(next);
            self.distance = f64::from(dist) + bias;
            self.odometer = odom;
        }
        let step: f64 = if scale == 1 {
            100.
        } else if carplay {
            5.
        } else if dist >= 300 {
            100.
        } else if dist >= 10 {
            10.
        } else {
            5.
        };
        let travel = (odom - self.odometer).max(0.);
        let floor = if carplay && travel > (2. * step).max(60.) {
            0.
        } else {
            (f64::from(dist) - step).max(0.)
        };
        out.set_vehicle_navi_turn_info(turn);
        out.set_vehicle_navi_turn_distance(floor.max(self.distance - travel) as f32);
        out.set_vehicle_navi_turn_next_distance(
            distance(
                get(&v, "TBT_NEXT_DISTANCE")? as u32,
                get(&v, "TBT_NEXT_SCALE")? as u8,
                get(&v, "TBT_NEXT_DIST_DECIMAL")? as u8,
            )
            .unwrap_or_default() as f32,
        );
        Ok(())
    }
}
