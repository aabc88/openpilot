//! Casper EV only. Qualify a brief loss of the empty-track codes on the
//! original cruise RX bus. Never replace the raw FCA fault with the verdict.
use openpilot_can::{parser::Parser, Error};
use openpilot_cereal::car_capnp::car_state;

const MAX_GAP_NS: u64 = 50_000_000;
const MIN_EMPTY_NS: u64 = 100_000_000;
const STABLE_EMPTY_NS: u64 = 400_000_000;
const MAX_INTERRUPTION_NS: u64 = 200_000_000;
const RECOVERY_EVIDENCE_NS: u64 = 1_000_000_000;

#[derive(Default)]
pub(super) struct Recovery {
    last_ns: u64,
    empty_since: Option<u64>,
    last_empty: u64,
    pair: Option<Pair>,
    recovered_at: Option<u64>,
}

struct Pair {
    start: u64,
    last: u64,
    stable: bool,
}

#[derive(PartialEq, Eq)]
enum Target {
    Empty,
    Unavailable,
    Lead,
    Invalid,
}

fn fresh(parser: &Parser, name: &str) -> bool {
    let Some(address) = parser.dbc.names.get(name) else {
        return false;
    };
    let stamp = parser.states.get(address).and_then(|s| s.timestamps.back());
    stamp.is_some_and(|&t| t > 0 && t <= parser.last_update && parser.last_update - t <= MAX_GAP_NS)
        && parser.raw.get(address).is_some_and(|data| data.len() == 8)
}

impl Recovery {
    pub(super) fn publish(
        &mut self,
        parser: &mut Parser,
        now: u64,
        mut ret: car_state::Builder<'_>,
        warning_or_braking: bool,
    ) -> Result<bool, Error> {
        let fail = parser.signal("FCA11", "FCA_Failinfo")?;
        let status = parser.signal("FCA11", "FCA_Status")?;
        let fault = fail != 0. || status == 3.;
        ret.set_stock_scc_fault(fault);

        // With openpilot longitudinal the stock cruise UI may not read SCC11.
        let obj = parser.signal_lazy("SCC11", "ACC_ObjStatus", now)?;
        let target = if ["FCA11", "SCC11", "SCC12"]
            .into_iter()
            .all(|name| fresh(parser, name))
            && !warning_or_braking
            && matches!(fail, 0. | 3.)
            && matches!(status, 2. | 3.)
            && parser.signal("SCC12", "ACCFailInfo")? == 0.
            && parser.signal("SCC12", "AEB_Failinfo")? == 0.
            && parser.signal("SCC12", "AEB_CmdAct")? == 0.
        {
            let valid = parser.signal("SCC11", "ObjValid")? != 0.;
            let dist = (parser.signal("SCC11", "ACC_ObjDist")? * 10.).round();
            let speed = ((parser.signal("SCC11", "ACC_ObjRelSpd")? + 170.) * 10.).round();
            match (obj, valid, dist, speed) {
                (0., false, 2046., 4094.) => Target::Empty,
                (2., false, 2047., 4095.) => Target::Unavailable,
                (1., true, d, s) if d < 2046. && s < 4094. => Target::Lead,
                _ => Target::Invalid,
            }
        } else {
            Target::Invalid
        };
        let recovered = self.update(parser.last_update, target, fault, fail == 3.);
        ret.set_stock_scc_no_lead_recovery(recovered);
        ret.set_stock_scc_no_lead_interruption(self.pair.as_ref().is_some_and(|p| p.stable));
        Ok(fault)
    }

    fn update(&mut self, now: u64, target: Target, fault: bool, fca_failed: bool) -> bool {
        if now < self.last_ns || now - self.last_ns > MAX_GAP_NS {
            *self = Self::default();
        }
        self.last_ns = now;
        if target == Target::Invalid || (target == Target::Lead && fault) {
            *self = Self::default();
            return false;
        }
        if target == Target::Unavailable || fault {
            self.recovered_at = None;
            let Some(since) = self.empty_since else {
                return false;
            };
            let paired = target == Target::Unavailable && fca_failed;
            if self.pair.is_none() {
                if now - self.last_empty > MAX_GAP_NS || now - since < MIN_EMPTY_NS {
                    *self = Self::default();
                    return false;
                }
                // Either message may arrive first. Only a stable empty history
                // permits deferral before recovery is actually observed.
                if !paired {
                    return false;
                }
                self.pair = Some(Pair {
                    start: now,
                    last: now,
                    stable: now - since >= STABLE_EMPTY_NS,
                });
            }
            if let Some(pair) = &mut self.pair {
                if paired {
                    pair.last = now;
                }
                if now - pair.start >= MAX_INTERRUPTION_NS || now - pair.last > MAX_GAP_NS {
                    *self = Self::default();
                }
            }
            return false;
        }
        if target == Target::Empty {
            if let Some(pair) = self.pair.take() {
                self.empty_since = Some(now);
                if now - pair.start < MAX_INTERRUPTION_NS {
                    self.recovered_at = Some(now);
                }
            }
            self.empty_since.get_or_insert(now);
            self.last_empty = now;
        } else {
            // A lead may appear after recovery, never in place of an empty sample.
            self.empty_since = None;
            self.pair = None;
        }
        self.recovered_at
            .is_some_and(|t| now - t < RECOVERY_EVIDENCE_NS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::{dbc::Dbc, packer::Packer, Frame, Packet};
    use std::{path::Path, sync::Arc};

    const MS: u64 = 1_000_000;

    fn history(ms: u64) -> Recovery {
        let mut tracker = Recovery::default();
        for t in (0..ms).step_by(10) {
            assert!(!tracker.update(t * MS, Target::Empty, false, false));
        }
        tracker
    }

    #[test]
    fn short_history_can_only_qualify_after_return_to_empty() {
        for (before, defer, recover) in [
            (90, false, false),
            (100, false, true),
            (390, false, true),
            (400, true, true),
        ] {
            let mut tracker = history(before);
            let start = before * MS;
            assert!(!tracker.update(start, Target::Unavailable, true, true));
            assert_eq!(tracker.pair.as_ref().is_some_and(|p| p.stable), defer);
            assert_eq!(
                tracker.update(start + 20 * MS, Target::Empty, false, false),
                recover
            );
        }
    }

    #[test]
    fn skew_and_interruption_boundaries_and_lead_reacquisition() {
        let mut tracker = history(500);
        assert!(!tracker.update(500 * MS, Target::Unavailable, false, false));
        for t in (520..640).step_by(20) {
            assert!(!tracker.update(t * MS, Target::Unavailable, true, true));
        }
        // FCA may trail SCC11, but only the faulted samples count toward skew.
        assert!(!tracker.update(670 * MS, Target::Empty, true, true));
        assert!(tracker.update(690 * MS, Target::Empty, false, false));
        for t in (710..1690).step_by(20) {
            assert!(tracker.update(t * MS, Target::Lead, false, false));
        }
        assert!(!tracker.update(1690 * MS, Target::Lead, false, false));

        for duration in [199, 200] {
            let mut tracker = history(500);
            for t in (500..690).step_by(20) {
                tracker.update(t * MS, Target::Unavailable, true, true);
            }
            assert_eq!(
                tracker.update((500 + duration) * MS, Target::Empty, false, false),
                duration < 200
            );
        }
    }

    #[test]
    fn lost_evidence_cannot_be_repaired_by_a_later_empty_sample() {
        for (t, target, fault) in [
            (499, Target::Empty, false),
            (551, Target::Unavailable, true),
            (520, Target::Invalid, true),
            (520, Target::Lead, false),
            (520, Target::Lead, true),
        ] {
            let mut tracker = history(500);
            tracker.update(500 * MS, Target::Unavailable, true, true);
            assert!(!tracker.update(t * MS, target, fault, fault));
            assert!(!tracker.update((t + 20) * MS, Target::Empty, false, false));
        }
    }

    #[test]
    fn original_dbc_frames_publish_fault_interruption_and_recovery_separately() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_kia_generic.dbc");
        let dbc = Arc::new(Dbc::load(&path).unwrap());
        let mut packer = Packer::new(dbc.clone());
        for problem in [
            "none",
            "stale",
            "scc",
            "wrong_speed",
            "other_fail",
            "warning",
        ] {
            let mut parser = Parser::new(dbc.clone(), 2, 0);
            let mut tracker = Recovery::default();
            for name in ["FCA11", "SCC11", "SCC12"] {
                parser.add(name, None, false, 0).unwrap();
            }
            for t in (20..=540).step_by(20) {
                let now = t * MS;
                let bad = t == 500;
                let mut frames = Vec::new();
                let mut add = |name: &str, values: &[(&str, f64)]| {
                    frames.push(Frame {
                        bus: 2,
                        address: dbc.message(name).unwrap().address,
                        data: packer.pack(name, values, None).unwrap(),
                    });
                };
                add(
                    "FCA11",
                    &[
                        ("FCA_Status", 2.),
                        (
                            "FCA_Failinfo",
                            if !bad {
                                0.
                            } else if problem == "other_fail" {
                                1.
                            } else {
                                3.
                            },
                        ),
                    ],
                );
                add(
                    "SCC11",
                    &[
                        ("ACC_ObjStatus", if bad { 2. } else { 0. }),
                        ("ACC_ObjDist", if bad { 204.7 } else { 204.6 }),
                        (
                            "ACC_ObjRelSpd",
                            if bad && problem != "wrong_speed" {
                                239.5
                            } else {
                                239.4
                            },
                        ),
                    ],
                );
                if problem != "stale" || !(460..=500).contains(&t) {
                    add(
                        "SCC12",
                        &[("ACCFailInfo", if bad && problem == "scc" { 1. } else { 0. })],
                    );
                }
                parser
                    .update(&[Packet {
                        mono_time: now,
                        frames,
                    }])
                    .unwrap();
                let mut msg = capnp::message::Builder::new_default();
                let cs = msg.init_root::<car_state::Builder<'_>>();
                assert_eq!(
                    tracker
                        .publish(&mut parser, now, cs, bad && problem == "warning")
                        .unwrap(),
                    bad
                );
                let cs = msg.get_root_as_reader::<car_state::Reader<'_>>().unwrap();
                assert_eq!(cs.get_stock_scc_fault(), bad);
                assert_eq!(
                    cs.get_stock_scc_no_lead_interruption(),
                    bad && problem == "none",
                    "{problem} {t}"
                );
                assert_eq!(
                    cs.get_stock_scc_no_lead_recovery(),
                    t > 500 && problem == "none",
                    "{problem} {t}"
                );
            }
        }
    }
}
