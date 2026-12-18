use super::{
    decel::Deceleration,
    finite,
    geometry::{Model, Parameters, Vehicle},
    round, Job, BAD_LOG, BRAKE, ENABLED, GAS, LAT, LONG, STEER,
};
use capnp::dynamic_value::Reader;
use openpilot_cereal::log_capnp::{
    controls_state::lateral_control_state, event, live_calibration_data,
};
use serde_json::{json, Value};

const DEFAULT_HEIGHT: f64 = 1.22;

pub(super) fn text(value: capnp::text::Reader<'_>, limit: usize) -> String {
    super::super::one_line(&String::from_utf8_lossy(value.as_bytes()), limit)
}

pub(super) fn name<T: Into<Reader<'static>>>(value: Result<T, capnp::NotInSchema>) -> String {
    let v = match value {
        Err(raw) => return raw.0.to_string(),
        Ok(v) => v,
    };
    let Reader::Enum(e) = v.into() else {
        return String::new();
    };
    e.get_enumerant()
        .ok()
        .flatten()
        .and_then(|item| item.get_proto().get_name().ok())
        .and_then(|s| s.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| e.get_value().to_string())
}

#[derive(Default)]
pub(super) struct Car {
    pub flags: u16,
    pub speed: f64,
    pub accel: f64,
    pub angle: f64,
    pub rate: f64,
    pub torque: f64,
    pub cruise: f64,
    pub set: f64,
}

#[derive(Default)]
pub(super) struct Controls {
    pub curve: f64,
    pub plan: Option<f64>,
    pub desired: Option<f64>,
    pub actual: Option<f64>,
}

#[derive(Default)]
pub(super) struct Lead {
    pub flags: u16,
    pub distance: Option<f64>,
    pub speed: Option<f64>,
    pub y: Option<f64>,
}

#[derive(Default)]
pub(super) struct Alert {
    pub text: String,
    pub detail: String,
    pub status: String,
}

#[derive(Default)]
pub(super) struct State {
    pub car: Car,
    pub controls: Controls,
    pub control_flags: u16,
    pub drive_flags: u16,
    pub torque: f64,
    pub accel: f64,
    pub alert: Alert,
    pub lead: Lead,
    pub decel: Deceleration,
    pub vehicle: Option<Vehicle>,
    pub params: Parameters,
    pub model: Model,
    sensor: String,
    calibration: Option<Value>,
    anchor: Option<(u64, u64)>,
    branch: String,
    commit: String,
    device: String,
}

fn flag(bit: u16, set: bool) -> u16 {
    if set {
        bit
    } else {
        0
    }
}

impl State {
    // Slow metadata can appear after the first frame. A not-yet-calibrated
    // sample must not mask the first usable calibration.
    pub fn prelude(&mut self, events: &[event::Reader<'_>], job: &Job) -> Result<(), &'static str> {
        let mut seen = [false; 5];
        for (i, ev) in events.iter().enumerate() {
            if i % 2000 == 0 {
                job.check()?;
            }
            let slot = match ev.which() {
                Ok(event::InitData(_)) => 0,
                Ok(event::CarParams(_)) => 1,
                Ok(event::LiveParameters(_)) => 2,
                Ok(event::RoadCameraState(_)) => 3,
                Ok(event::LiveCalibration(_)) => 4,
                _ => continue,
            };
            if !seen[slot] {
                self.apply(*ev).map_err(|_| BAD_LOG)?;
                seen[slot] = slot != 4 || self.calibration.is_some();
                if seen.iter().all(|v| *v) {
                    break;
                }
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, ev: event::Reader<'_>) -> capnp::Result<()> {
        match ev.which()? {
            event::CarState(cs) => {
                let cs = cs?;
                let cluster = finite(cs.get_v_cruise_cluster());
                let set = if 1. < cluster && cluster < 250. {
                    cluster / 3.6
                } else {
                    let speed = finite(cs.get_cruise_state()?.get_speed());
                    if 0.3 < speed && speed < 70. {
                        speed
                    } else {
                        0.
                    }
                };
                self.car = Car {
                    flags: flag(STEER, cs.get_steering_pressed())
                        | flag(GAS, cs.get_gas_pressed())
                        | flag(BRAKE, cs.get_brake_pressed())
                        | flag(1 << 6, cs.get_left_blinker())
                        | flag(1 << 7, cs.get_right_blinker())
                        | flag(1 << 8, cs.get_standstill()),
                    speed: finite(cs.get_v_ego()),
                    accel: finite(cs.get_a_ego()),
                    angle: finite(cs.get_steering_angle_deg()),
                    rate: finite(cs.get_steering_rate_deg()),
                    torque: finite(cs.get_steering_torque()),
                    cruise: finite(cs.get_v_cruise()),
                    set,
                };
            }
            event::ControlsState(ctl) => {
                let ctl = ctl?;
                let curve = finite(ctl.get_curvature());
                let plan = finite(ctl.get_desired_curvature());
                let (desired, actual) = match ctl.get_lateral_control_state().which() {
                    Ok(lateral_control_state::TorqueState(Ok(ts))) => (
                        finite(ts.get_desired_lateral_accel()),
                        finite(ts.get_actual_lateral_accel()),
                    ),
                    _ => {
                        let v2 = self.car.speed.powi(2);
                        (plan * v2, curve * v2)
                    }
                };
                self.controls = Controls {
                    curve,
                    plan: Some(plan),
                    desired: Some(desired),
                    actual: Some(actual),
                };
            }
            event::CarControl(cc) => {
                let cc = cc?;
                self.control_flags =
                    flag(LAT, cc.get_lat_active()) | flag(LONG, cc.get_long_active());
                let actuators = cc.get_actuators()?;
                self.torque = finite(actuators.get_torque());
                self.accel = finite(actuators.get_accel());
            }
            event::SelfdriveState(sd) => {
                let sd = sd?;
                self.drive_flags =
                    flag(ENABLED, sd.get_enabled()) | flag(1 << 11, sd.get_experimental_mode());
                self.alert = Alert {
                    text: text(sd.get_alert_text1()?, 80),
                    detail: text(sd.get_alert_text2()?, 80),
                    status: name(sd.get_alert_status()),
                };
            }
            event::LongitudinalPlan(plan) => self.decel.plan(plan?),
            event::CarrotMan(cm) => self.decel.candidates(cm?)?,
            event::ModelV2(model) => self.model = Model::read(model?)?,
            event::RadarState(radar) => {
                let lead = radar?.get_lead_one()?;
                self.lead = if lead.get_status() {
                    Lead {
                        flags: (1 << 9) | flag(1 << 10, lead.get_radar()),
                        distance: Some(finite(lead.get_d_rel())),
                        speed: Some(finite(lead.get_v_lead())),
                        y: Some(finite(lead.get_y_rel())),
                    }
                } else {
                    Lead::default()
                };
            }
            event::LiveParameters(lp) => {
                let lp = lp?;
                self.params = Parameters {
                    ratio: finite(lp.get_steer_ratio()),
                    stiffness: finite(lp.get_stiffness_factor()),
                    offset: finite(lp.get_angle_offset_deg()),
                    roll: finite(lp.get_roll()),
                };
            }
            event::LiveCalibration(lc) => {
                let lc = lc?;
                if lc.get_cal_status() == Ok(live_calibration_data::Status::Calibrated) {
                    let rpy = lc.get_rpy_calib()?;
                    if rpy.len() == 3 {
                        let rpy: Vec<_> = rpy.iter().map(|v| round(finite(v), 5)).collect();
                        let height = lc
                            .get_height()?
                            .iter()
                            .next()
                            .map(|v| round(finite(v), 3))
                            .unwrap_or(DEFAULT_HEIGHT);
                        self.calibration = Some(json!({"rpy":rpy,"height":height}));
                    }
                }
            }
            event::CarParams(cp) => self.vehicle = Some(Vehicle::read(cp?)?),
            event::RoadCameraState(camera) if self.sensor.is_empty() => {
                self.sensor = name(camera?.get_sensor());
            }
            event::InitData(init) => {
                let init = init?;
                self.branch = text(init.get_git_branch()?, 40);
                self.commit = text(init.get_git_commit()?, 8);
                self.device = name(init.get_device_type());
                let wall = init.get_wall_time_nanos();
                if wall > 1_600_000_000_000_000_000 {
                    self.anchor = Some((ev.get_log_mono_time(), wall));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn metadata(self, first: Option<u64>, segments: Vec<Value>, route: &str) -> Value {
        let start = self.anchor.zip(first).map(|((mono, wall), frame)| {
            (i128::from(wall) + i128::from(frame) - i128::from(mono)) / 1_000_000
        });
        let (width, height, focal) = if self.sensor == "os04c10" {
            (1344, 760, 1141.5)
        } else {
            (1928, 1208, 2648.0)
        };
        let vehicle = self.vehicle.as_ref();
        let ratio = round(self.params.ratio, 2);
        json!({
            "route":route, "segments":segments, "startWallMs":start,
            "car":vehicle.map_or("", |v| v.car.as_str()),
            "steerControl":vehicle.map_or("", |v| v.control.as_str()),
            "wheelbase":vehicle.map(|v| round(v.wheelbase, 3)),
            "steerRatio":if ratio != 0. { Some(ratio) } else { vehicle.map(|v| round(v.ratio, 2)) },
            "branch":self.branch, "commit":self.commit, "device":self.device,
            "camera":{"sensor":self.sensor,"width":width,"height":height,"focal":focal},
            "calib":self.calibration.unwrap_or_else(|| json!({"rpy":[0.,0.,0.],"height":DEFAULT_HEIGHT,"missing":true})),
        })
    }
}
