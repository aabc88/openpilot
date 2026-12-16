//! NewUi 3 robot face: mood and motion model (`mici/onroad/robot_face_model.py`).
//!
//! Pure Rust, no drawing. Every part of the face is a damped spring with its
//! own stiffness so eyes lead and the head follows; blinks, saccades, slow
//! drift, breathing and idle habits keep it alive between events; driving
//! events trigger short choreographies (anticipation, action, settle).

use std::{
    collections::HashMap,
    f64::consts::PI,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn clamp(v: f64, a: f64, b: f64) -> f64 {
    if v < a {
        a
    } else if v > b {
        b
    } else {
        v
    }
}

pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

pub fn fract(x: f64) -> f64 {
    x - x.floor()
}

pub fn ease_out_cubic(x: f64) -> f64 {
    1.0 - (1.0 - x).powi(3)
}

pub fn ease_in_out_sine(x: f64) -> f64 {
    -((PI * x).cos() - 1.0) / 2.0
}

pub fn ease_out_back(x: f64) -> f64 {
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
}

fn rnd(n: f64) -> f64 {
    fract((n * 12.9898 + 78.233).sin() * 43758.5453) * 2.0 - 1.0
}

pub fn vnoise(x: f64, seed: f64) -> f64 {
    let i = x.floor();
    let f = x - i;
    let u = f * f * (3.0 - 2.0 * f);
    lerp(rnd(i + seed * 101.3), rnd(i + 1.0 + seed * 101.3), u)
}

pub fn fbm(x: f64, seed: f64) -> f64 {
    vnoise(x, seed) * 0.62
        + vnoise(x * 2.13, seed + 7.0) * 0.27
        + vnoise(x * 4.71, seed + 13.0) * 0.11
}

/// Deterministic zero-dependency PRNG (SplitMix64) for blinks, gaze and idle
/// behaviors; tests pass a fixed seed for reproducible motion.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn from_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn from_entropy() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64);
        Self::from_seed(nanos ^ 0xa076_1d64_78bd_642f)
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    pub fn next_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }
}

/// Second-order damped spring matching `Spring` in `robot_face_model.py`.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub v: f64,
    pub t: f64,
    pub vel: f64,
    pub k: f64,
    pub c: f64,
}

impl Spring {
    pub fn new(v: f64, k: f64, zeta: f64) -> Self {
        Self {
            v,
            t: v,
            vel: 0.0,
            k,
            c: 2.0 * k.sqrt() * zeta,
        }
    }

    pub fn step(&mut self, dt: f64) {
        let a = self.k * (self.t - self.v) - self.c * self.vel;
        self.vel += a * dt;
        self.v += self.vel * dt;
    }
}

/// All 40 springs owned by [`FaceModel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum SpringId {
    W = 0,
    H = 1,
    Up = 2,
    Tilt = 3,
    Low = 4,
    Smile = 5,
    Sag = 6,
    Asym = 7,
    Blush = 8,
    MO = 9,
    Green = 10,
    Amber = 11,
    Flash = 12,
    Bright = 13,
    Red = 14,
    Drive = 15,
    Hands = 16,
    Grip = 17,
    GxL = 18,
    GyL = 19,
    GxR = 20,
    GyR = 21,
    WL = 22,
    WR = 23,
    Hx = 24,
    Hy = 25,
    Rot = 26,
    Pitch = 27,
    Ex = 28,
    Ey = 29,
    Er = 30,
    Steer = 31,
    PShades = 32,
    PQuest = 33,
    PBulb = 34,
    PNightcap = 35,
    PPhones = 36,
    PBeacon = 37,
    PWhistle = 38,
    PBuckle = 39,
}

const SPRING_COUNT: usize = 40;

const RESET_SPRINGS: [SpringId; 29] = [
    SpringId::Up,
    SpringId::Tilt,
    SpringId::Low,
    SpringId::Smile,
    SpringId::Sag,
    SpringId::Asym,
    SpringId::Blush,
    SpringId::MO,
    SpringId::Green,
    SpringId::Amber,
    SpringId::Red,
    SpringId::Flash,
    SpringId::Drive,
    SpringId::Hands,
    SpringId::Grip,
    SpringId::Ex,
    SpringId::Ey,
    SpringId::Er,
    SpringId::Pitch,
    SpringId::WL,
    SpringId::WR,
    SpringId::PShades,
    SpringId::PQuest,
    SpringId::PBulb,
    SpringId::PNightcap,
    SpringId::PPhones,
    SpringId::PBeacon,
    SpringId::PWhistle,
    SpringId::PBuckle,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Happy,
    Focus,
    Surprised,
    Worried,
    Sigh,
    Drowsy,
    Asleep,
    Curious,
    Contact,
    Think,
    Vibe,
    Shy,
    Bored,
    Ah,
    Stretch,
}

impl Mood {
    fn keep_green(self) -> bool {
        matches!(self, Self::Vibe | Self::Contact | Self::Shy)
    }

    fn is_idle_like(self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::Focus
                | Self::Curious
                | Self::Contact
                | Self::Think
                | Self::Vibe
                | Self::Shy
                | Self::Bored
        )
    }

    fn targets(self) -> [(SpringId, f64); 14] {
        // Unlisted keys fall back to BASE: w=96, h=112, others=0.
        let mut t = [
            (SpringId::W, 96.0),
            (SpringId::H, 112.0),
            (SpringId::Up, 0.0),
            (SpringId::Tilt, 0.0),
            (SpringId::Low, 0.0),
            (SpringId::Smile, 0.0),
            (SpringId::Sag, 0.0),
            (SpringId::Asym, 0.0),
            (SpringId::Blush, 0.0),
            (SpringId::MO, 0.0),
            (SpringId::Green, 0.0),
            (SpringId::Amber, 0.0),
            (SpringId::Red, 0.0),
            (SpringId::Flash, 0.0),
        ];
        let set = |arr: &mut [(SpringId, f64); 14], id: SpringId, val: f64| {
            for (k, v) in arr.iter_mut() {
                if *k == id {
                    *v = val;
                    break;
                }
            }
        };
        match self {
            Self::Idle => {}
            Self::Happy => {
                set(&mut t, SpringId::W, 108.0);
                set(&mut t, SpringId::H, 96.0);
                set(&mut t, SpringId::Low, 0.46);
                set(&mut t, SpringId::Smile, 1.0);
                set(&mut t, SpringId::Blush, 0.9);
                set(&mut t, SpringId::Green, 0.7);
            }
            Self::Focus => {
                set(&mut t, SpringId::W, 100.0);
                set(&mut t, SpringId::H, 90.0);
                set(&mut t, SpringId::Up, 0.12);
                set(&mut t, SpringId::Tilt, 0.14);
                set(&mut t, SpringId::Low, 0.07);
                set(&mut t, SpringId::Smile, 0.25);
                set(&mut t, SpringId::Green, 0.9);
            }
            Self::Surprised => {
                set(&mut t, SpringId::W, 120.0);
                set(&mut t, SpringId::H, 146.0);
                set(&mut t, SpringId::MO, 0.9);
                set(&mut t, SpringId::Flash, 1.0);
            }
            Self::Worried => {
                set(&mut t, SpringId::W, 90.0);
                set(&mut t, SpringId::H, 102.0);
                set(&mut t, SpringId::Up, 0.26);
                set(&mut t, SpringId::Tilt, -0.68);
                set(&mut t, SpringId::Low, 0.09);
                set(&mut t, SpringId::Smile, -0.3);
                set(&mut t, SpringId::Amber, 1.0);
            }
            Self::Sigh => {
                set(&mut t, SpringId::W, 98.0);
                set(&mut t, SpringId::H, 98.0);
                set(&mut t, SpringId::Up, 0.38);
                set(&mut t, SpringId::Tilt, -0.12);
                set(&mut t, SpringId::Low, 0.1);
                set(&mut t, SpringId::Sag, 0.3);
                set(&mut t, SpringId::MO, 0.32);
            }
            Self::Drowsy => {
                set(&mut t, SpringId::W, 102.0);
                set(&mut t, SpringId::H, 104.0);
                set(&mut t, SpringId::Up, 0.55);
                set(&mut t, SpringId::Tilt, 0.04);
                set(&mut t, SpringId::Low, 0.12);
                set(&mut t, SpringId::Smile, 0.1);
                set(&mut t, SpringId::Sag, 0.5);
            }
            Self::Asleep => {
                set(&mut t, SpringId::W, 104.0);
                set(&mut t, SpringId::H, 104.0);
                set(&mut t, SpringId::Up, 1.0);
                set(&mut t, SpringId::Low, 0.1);
                set(&mut t, SpringId::Smile, 0.2);
                set(&mut t, SpringId::Sag, 0.4);
            }
            Self::Curious => {
                set(&mut t, SpringId::W, 98.0);
                set(&mut t, SpringId::H, 112.0);
                set(&mut t, SpringId::Up, 0.04);
                set(&mut t, SpringId::Tilt, 0.1);
                set(&mut t, SpringId::Asym, 0.18);
            }
            Self::Contact => {
                set(&mut t, SpringId::W, 100.0);
                set(&mut t, SpringId::H, 104.0);
                set(&mut t, SpringId::Up, 0.06);
                set(&mut t, SpringId::Low, 0.16);
                set(&mut t, SpringId::Smile, 0.45);
                set(&mut t, SpringId::Blush, 0.35);
            }
            Self::Think => {
                set(&mut t, SpringId::W, 96.0);
                set(&mut t, SpringId::H, 108.0);
                set(&mut t, SpringId::Tilt, -0.14);
                set(&mut t, SpringId::Low, 0.05);
                set(&mut t, SpringId::Asym, -0.06);
            }
            Self::Vibe => {
                set(&mut t, SpringId::W, 102.0);
                set(&mut t, SpringId::H, 100.0);
                set(&mut t, SpringId::Up, 0.1);
                set(&mut t, SpringId::Low, 0.22);
                set(&mut t, SpringId::Smile, 0.55);
                set(&mut t, SpringId::Blush, 0.3);
            }
            Self::Shy => {
                set(&mut t, SpringId::W, 94.0);
                set(&mut t, SpringId::H, 100.0);
                set(&mut t, SpringId::Up, 0.2);
                set(&mut t, SpringId::Tilt, -0.15);
                set(&mut t, SpringId::Low, 0.14);
                set(&mut t, SpringId::Smile, 0.4);
                set(&mut t, SpringId::Blush, 0.85);
            }
            Self::Bored => {
                set(&mut t, SpringId::W, 98.0);
                set(&mut t, SpringId::H, 100.0);
                set(&mut t, SpringId::Up, 0.32);
                set(&mut t, SpringId::Tilt, 0.05);
                set(&mut t, SpringId::Low, 0.06);
                set(&mut t, SpringId::Sag, 0.3);
            }
            Self::Ah => {
                set(&mut t, SpringId::W, 100.0);
                set(&mut t, SpringId::H, 96.0);
                set(&mut t, SpringId::Up, 0.4);
                set(&mut t, SpringId::Tilt, -0.2);
                set(&mut t, SpringId::Low, 0.12);
                set(&mut t, SpringId::MO, 0.35);
            }
            Self::Stretch => {
                set(&mut t, SpringId::W, 106.0);
                set(&mut t, SpringId::H, 118.0);
                set(&mut t, SpringId::Up, 0.97);
                set(&mut t, SpringId::Low, 0.1);
                set(&mut t, SpringId::Smile, 0.7);
                set(&mut t, SpringId::MO, 0.5);
            }
        }
        t
    }
}

pub const DM_ALERTS: [&str; 6] = [
    "driverDistracted",
    "driverUnresponsive",
    "promptDriverDistracted",
    "promptDriverUnresponsive",
    "preDriverDistracted",
    "preDriverUnresponsive",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Event {
    Brake,
    Dm,
    Engage,
    Disengage,
    DmClear,
    Go,
    Sleepy,
    Bsm,
    Seatbelt,
    Cutin,
    Hazard,
    LeadGo,
    Reverse,
    Park,
    Hello,
    LaneGo,
    LaneDone,
    Curve,
    SlowSteer,
    SteerBack,
    Gas,
    Override,
}

impl Event {
    pub const fn prio(self) -> i32 {
        match self {
            Self::Brake | Self::Dm => 5,
            Self::Bsm | Self::Seatbelt => 4,
            Self::Engage | Self::Disengage | Self::DmClear | Self::Cutin | Self::Hazard => 3,
            Self::Go | Self::LeadGo | Self::Reverse | Self::Park => 2,
            Self::Hello
            | Self::LaneGo
            | Self::LaneDone
            | Self::Curve
            | Self::SlowSteer
            | Self::SteerBack => 1,
            Self::Sleepy | Self::Gas | Self::Override => 0,
        }
    }

    pub const fn cooldown(self) -> f64 {
        match self {
            Self::Bsm => 4.0,
            Self::Cutin => 6.0,
            Self::LeadGo | Self::Gas | Self::Hazard | Self::Park => 10.0,
            Self::Curve => 40.0,
            Self::SlowSteer => 20.0,
            Self::Seatbelt => 30.0,
            Self::Reverse => 5.0,
            Self::Override => 15.0,
            _ => 0.0,
        }
    }

    const fn wakes(self) -> bool {
        matches!(self, Self::LeadGo)
    }

    const fn cuts_speed(self) -> bool {
        matches!(
            self,
            Self::Brake | Self::Dm | Self::Bsm | Self::Disengage | Self::Seatbelt
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EyeShape {
    Star,
    Heart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behavior {
    Curious,
    Contact,
    Wink,
    Pursuit,
    Think,
    Scan,
    Mirror,
    Peek,
    Shy,
    Giggle,
    Hum,
    Stretch,
    Roll,
    Sneeze,
    Sigh,
    Cool,
    Love,
    Nod,
    Sign,
    Lane,
    Cruise,
    Proud,
    Lockin,
    Driver,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BehaviorMode {
    Idle,
    Focus,
    Both,
}

struct BehaviorSpec {
    behavior: Behavior,
    mode: BehaviorMode,
    weight: f64,
    min_idle: f64,
}

const BEHAVIORS: [BehaviorSpec; 24] = [
    BehaviorSpec { behavior: Behavior::Curious, mode: BehaviorMode::Idle, weight: 2.6, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Contact, mode: BehaviorMode::Both, weight: 3.0, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Wink, mode: BehaviorMode::Both, weight: 1.3, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Pursuit, mode: BehaviorMode::Idle, weight: 2.4, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Think, mode: BehaviorMode::Idle, weight: 1.6, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Scan, mode: BehaviorMode::Both, weight: 2.0, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Mirror, mode: BehaviorMode::Both, weight: 1.6, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Peek, mode: BehaviorMode::Idle, weight: 1.3, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Shy, mode: BehaviorMode::Idle, weight: 1.2, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Giggle, mode: BehaviorMode::Idle, weight: 1.3, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Hum, mode: BehaviorMode::Both, weight: 1.4, min_idle: 6.0 },
    BehaviorSpec { behavior: Behavior::Stretch, mode: BehaviorMode::Idle, weight: 1.0, min_idle: 8.0 },
    BehaviorSpec { behavior: Behavior::Roll, mode: BehaviorMode::Idle, weight: 1.0, min_idle: 8.0 },
    BehaviorSpec { behavior: Behavior::Sneeze, mode: BehaviorMode::Idle, weight: 0.7, min_idle: 5.0 },
    BehaviorSpec { behavior: Behavior::Sigh, mode: BehaviorMode::Idle, weight: 1.0, min_idle: 12.0 },
    BehaviorSpec { behavior: Behavior::Cool, mode: BehaviorMode::Both, weight: 1.5, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Love, mode: BehaviorMode::Both, weight: 1.3, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Nod, mode: BehaviorMode::Focus, weight: 2.0, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Sign, mode: BehaviorMode::Focus, weight: 1.6, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Lane, mode: BehaviorMode::Focus, weight: 1.8, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Cruise, mode: BehaviorMode::Focus, weight: 1.6, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Proud, mode: BehaviorMode::Both, weight: 1.2, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Lockin, mode: BehaviorMode::Focus, weight: 1.4, min_idle: 0.0 },
    BehaviorSpec { behavior: Behavior::Driver, mode: BehaviorMode::Focus, weight: 1.4, min_idle: 0.0 },
];

#[derive(Clone, Debug)]
pub struct FaceInputs {
    pub session: i64,
    pub engaged: bool,
    pub left_blinker: bool,
    pub right_blinker: bool,
    /// Degrees, + turning right (`carState.steeringAngleDeg` is + left).
    pub steer_deg: f64,
    pub v_ego: f64,
    pub a_ego: f64,
    pub standstill: bool,
    pub dm_alert: bool,
    pub fcw: bool,
    /// 0 off, 1 lane change starting, 2 finishing.
    pub lane_phase: i32,
    /// -1 left, 1 right.
    pub lane_dir: i32,
    pub blindspot_left: bool,
    pub blindspot_right: bool,
    /// Lead distance in m (0 = no lead).
    pub lead_d: f64,
    /// Lead speed in m/s.
    pub lead_v: f64,
    /// Steering torque applied, 1.0 = limit; + right.
    pub steer_torque: f64,
    pub cutin: bool,
    pub slow_steer: bool,
    pub music_on: bool,
    pub music_beats: Vec<f64>,
    pub music_period: f64,
    pub gas: bool,
    /// Lateral acceleration in m/s², + turning left.
    pub lat_accel: f64,
    pub hazard: bool,
    pub gear: String,
    pub seatbelt_off: bool,
    pub override_steer: bool,
    /// Cruise set speed in km/h (0 = not set).
    pub set_speed: f64,
}

impl Default for FaceInputs {
    fn default() -> Self {
        Self {
            session: 0,
            engaged: false,
            left_blinker: false,
            right_blinker: false,
            steer_deg: 0.0,
            v_ego: 0.0,
            a_ego: 0.0,
            standstill: false,
            dm_alert: false,
            fcw: false,
            lane_phase: 0,
            lane_dir: 0,
            blindspot_left: false,
            blindspot_right: false,
            lead_d: 0.0,
            lead_v: 0.0,
            steer_torque: 0.0,
            cutin: false,
            slow_steer: false,
            music_on: false,
            music_beats: Vec::new(),
            music_period: 0.5,
            gas: false,
            lat_accel: 0.0,
            hazard: false,
            gear: String::new(),
            seatbelt_off: false,
            override_steer: false,
            set_speed: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticleKind {
    Spark,
    Sweat,
    Z,
    Chev,
    Note,
    Heart,
    Streak,
    Speed,
    Bang,
    Puff,
    Beep,
    Wind,
    Skid,
}

#[derive(Clone, Debug)]
pub struct Particle {
    pub kind: ParticleKind,
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    pub life: f64,
    pub age: f64,
    pub size: f64,
    pub phase: f64,
    pub delay: f64,
    pub direction: i32,
    pub value: f64,
    pub prev: f64,
    pub since: f64,
}

impl Particle {
    pub fn new(kind: ParticleKind, x: f64, y: f64) -> Self {
        Self {
            kind,
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            life: 1.0,
            age: 0.0,
            size: 1.0,
            phase: 0.0,
            delay: 0.0,
            direction: 1,
            value: 0.0,
            prev: 0.0,
            since: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Blink {
    depth: f64,
    speed: f64,
    double: bool,
    t: f64,
}

#[derive(Clone, Copy, Debug)]
enum PathKind {
    Pursuit { side: f64 },
    Scan,
    Roll,
    Lane,
}

#[derive(Clone, Copy, Debug)]
enum PathDone {
    EndBehavior,
    BlinkAndEndBehavior,
    Sigh,
}

#[derive(Clone, Copy, Debug)]
struct GazePath {
    t0: f64,
    dur: f64,
    kind: PathKind,
    head: f64,
    done: PathDone,
}

impl GazePath {
    fn sample(&self, k: f64) -> (f64, f64) {
        match self.kind {
            PathKind::Pursuit { side } => (
                lerp(-0.95 * side, 0.95 * side, ease_in_out_sine(k)),
                -0.05 - (k * PI).sin() * 0.08,
            ),
            PathKind::Scan => (
                (k * PI * 2.0).sin() * 0.92,
                -0.05 + (k * PI * 4.0).sin() * 0.05,
            ),
            PathKind::Roll => (
                (k * PI * 2.0).sin() * 0.72,
                -(k * PI * 2.0).cos() * 0.58,
            ),
            PathKind::Lane => (
                (k * PI * 2.0).sin() * 0.12,
                0.22 + (k * PI * 5.0).sin().abs() * 0.18,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Osc {
    prop: SpringId,
    amp: f64,
    freq: f64,
    decay: f64,
    t: f64,
}

#[derive(Clone, Debug)]
struct Timer {
    at: f64,
    action: TimerAction,
    token: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
enum TimerAction {
    VibeEyesOpen,
    EngageHop,
    EngageLand,
    BlinkSlow(f64),
    EngageSettle,
    DisengageSweat,
    DisengageRecover,
    DisengageSettle,
    BrakePop,
    ClearTremble,
    BrakeDip,
    BrakeSigh,
    RestAndBlink,
    DmClearPuff(usize),
    SleepNod,
    SleepNodRecover,
    SleepNodSettle,
    SleepYawn,
    SleepYawnPeak,
    SleepYawnClose,
    SleepFallAsleep,
    GoLookLeft,
    GoLookRight,
    GoShake,
    DoubleBlink(f64),
    GoHappy,
    ApplyRestMood,
    HelloHalfOpen,
    HelloGlad,
    Kick(SpringId, f64),
    Settle,
    LaneStreak { i: usize, d: i32 },
    LaneSettle(f64),
    Sparkle(usize),
    BsmShake,
    BsmSettle,
    LeadGoLean,
    CutinRecover,
    GasClearQuest,
    SlowSteerBow,
    SlowSteerUnbow,
    SlowSteerForward,
    CurveWind { i: usize, d: i32 },
    CurveGlad,
    SetTarget(SpringId, f64),
    ReverseBeep,
    ParkSigh,
    EndBehavior,
    WinkClose(SpringId),
    ThinkIdea,
    BlinkAndEndBehavior,
    MirrorRight,
    MirrorCenter,
    PeekReturn,
    GiggleHop,
    HumStep { sgn: f64, note: bool },
    StretchRelease,
    SpawnHeart,
    ClearEyeShape,
    SneezeBuild,
    SneezeChoo,
    SneezeRecover,
    SignReturn,
    CruiseStep(f64),
    DriverReturn,
    SighFinish,
}

/// Column arrays describing a superellipse eye cut by upper and lower lids.
#[derive(Clone, Debug)]
pub struct EyeSpans {
    pub x: Vec<f64>,
    pub top: Vec<f64>,
    pub bottom: Vec<f64>,
    pub top_is_lid: Vec<bool>,
    pub visible: Vec<bool>,
}

/// Superellipse eye cut by quadratic upper and lower lids over `cols + 1`
/// cosine-clustered columns (`eye_span_arrays` in `robot_face_model.py`).
#[allow(clippy::too_many_arguments)]
pub fn eye_span_arrays(
    cx: f64,
    cy: f64,
    w: f64,
    h: f64,
    n: f64,
    up: f64,
    low: f64,
    tilt: f64,
    smile: f64,
    sag: f64,
    side: i32,
    cols: usize,
) -> EyeSpans {
    let count = cols + 1;
    let x0 = cx - w / 2.0;
    let y0 = cy - h / 2.0;
    let xl = x0 - 16.0;
    let xr = x0 + w + 16.0;
    let base = y0 - 3.0 + up * (h + 6.0);
    let t = tilt * h * 0.32;
    let (y_left, y_right) = if side < 0 {
        (base - t, base + t)
    } else {
        (base + t, base - t)
    };
    let y_mid = (y_left + y_right) / 2.0 + sag * h * 0.12;
    let lower_base = y0 + h + 3.0 - low * h;
    let lower_mid = lower_base - smile * h * 0.56;

    let mut xs = Vec::with_capacity(count);
    let mut top = Vec::with_capacity(count);
    let mut bottom = Vec::with_capacity(count);
    let mut top_is_lid = Vec::with_capacity(count);
    let mut visible = Vec::with_capacity(count);

    let half_w = (w / 2.0).max(1e-6);
    let span_x = (xr - xl).max(1e-6);
    for i in 0..count {
        let theta = if cols > 0 {
            PI * (i as f64) / (cols as f64)
        } else {
            0.0
        };
        let x = x0 + w * (1.0 - theta.cos()) / 2.0;
        let u = (x - xl) / span_x;
        let om = 1.0 - u;
        let upper = om * om * y_left + 2.0 * om * u * y_mid + u * u * y_right;
        let lower = om * om * lower_base + 2.0 * om * u * lower_mid + u * u * lower_base;
        let r = ((x - cx) / half_w).abs().min(1.0);
        let half = (h / 2.0) * (1.0 - r.powf(n)).max(0.0).powf(1.0 / n);
        let top_v = (cy - half).max(upper);
        let bot_v = (cy + half).min(lower);
        xs.push(x);
        top.push(top_v);
        bottom.push(bot_v);
        top_is_lid.push(upper > cy - half);
        visible.push(bot_v > top_v + 0.3);
    }

    EyeSpans {
        x: xs,
        top,
        bottom,
        top_is_lid,
        visible,
    }
}

/// Visible `(x, top, bottom, top_is_lid)` tuples left to right (`eye_spans`).
#[allow(clippy::too_many_arguments)]
pub fn eye_spans(
    cx: f64,
    cy: f64,
    w: f64,
    h: f64,
    n: f64,
    up: f64,
    low: f64,
    tilt: f64,
    smile: f64,
    sag: f64,
    side: i32,
    cols: usize,
) -> Vec<(f64, f64, f64, bool)> {
    let s = eye_span_arrays(cx, cy, w, h, n, up, low, tilt, smile, sag, side, cols);
    (0..s.x.len())
        .filter(|&i| s.visible[i])
        .map(|i| (s.x[i], s.top[i], s.bottom[i], s.top_is_lid[i]))
        .collect()
}

/// Driving-reactive mood, spring and choreography model (`FaceModel`).
#[derive(Debug)]
pub struct FaceModel {
    pub rng: Rng,
    springs: [Spring; SPRING_COUNT],
    pub clock: f64,
    pub session: Option<i64>,
    pub parts: Vec<Particle>,
    timers: Vec<Timer>,
    token: u64,
    oscs: Vec<Osc>,

    pub mood: Mood,
    pub engaged: bool,
    pub signal: i32,
    pub steer: f64,
    pub dm: bool,
    pub tremble: f64,
    pub sleep_stage: u8,
    pub attn: f64,
    pub idle_for: f64,
    pub stopped_for: f64,
    pub squeeze: bool,
    pub shake: f64,
    pub event_until: f64,
    pub prio: i32,
    pub last_event: Option<Event>,
    cooldown: HashMap<Event, f64>,
    pending: HashMap<Event, (f64, f64)>,
    brake_until: f64,
    lane_phase: i32,
    bsm_side: i32,
    lead_move_for: f64,
    curve_for: f64,
    pub effort: f64,
    pub effort_side: i32,
    cutin: bool,
    gas: bool,
    pub slow_steer: bool,
    handed_over: bool,
    hands_off_until: f64,
    pub hazard: bool,
    gear: String,
    override_steer: bool,
    pub set_speed: f64,
    pub music_on: bool,
    pub beat_at: f64,
    speed_intro: bool,
    pub beats: u64,
    sway: i32,
    music_quiet: f64,
    pub star_from: f64,
    pub star_until: f64,
    pub eye_shape: Option<EyeShape>,
    pub behavior: Option<Behavior>,
    pub behavior_timer: f64,
    last_behaviors: Vec<Behavior>,
    bump_timer: f64,
    blink: Option<Blink>,
    pub blink_timer: f64,
    pub blink_l: f64,
    pub blink_r: f64,
    target: (f64, f64),
    gaze_timer: f64,
    micro: (f64, f64),
    micro_timer: f64,
    path: Option<GazePath>,
    hold: Option<(f64, f64, f64)>,
    check_timer: f64,
    dm_look: i32,
    breath_phase: f64,
    pub breath: f64,
    pub tick_phase: f64,
    z_timer: f64,
}

impl Default for FaceModel {
    fn default() -> Self {
        Self::new(Rng::from_entropy())
    }
}

impl FaceModel {
    pub const DROWSY_AFTER_S: f64 = 45.0;
    pub const HARD_BRAKE: f64 = -3.5;
    pub const BRAKE_COOLDOWN_S: f64 = 3.0;
    pub const CURVE_ACCEL: f64 = 2.3;
    pub const CURVE_HOLD_S: f64 = 0.8;
    pub const SLOW_GREEN: f64 = 0.4;
    pub const EFFORT_FROM: f64 = 0.5;
    pub const EFFORT_FULL: f64 = 0.95;
    pub const SPEED_SHOW_S: f64 = 2.4;
    pub const SPEED_AFTER_ENGAGE_S: f64 = 0.9;

    pub fn new(rng: Rng) -> Self {
        let springs = [
            Spring::new(96.0, 170.0, 0.5),   // W
            Spring::new(112.0, 170.0, 0.46), // H
            Spring::new(0.0, 240.0, 0.78),   // Up
            Spring::new(0.0, 160.0, 0.72),   // Tilt
            Spring::new(0.0, 210.0, 0.76),   // Low
            Spring::new(0.0, 180.0, 0.64),   // Smile
            Spring::new(0.0, 110.0, 0.8),    // Sag
            Spring::new(0.0, 110.0, 0.68),   // Asym
            Spring::new(0.0, 26.0, 1.0),     // Blush
            Spring::new(0.0, 190.0, 0.58),   // MO
            Spring::new(0.0, 18.0, 1.0),     // Green
            Spring::new(0.0, 24.0, 1.0),     // Amber
            Spring::new(0.0, 80.0, 1.0),     // Flash
            Spring::new(1.0, 12.0, 1.0),     // Bright
            Spring::new(0.0, 60.0, 1.0),     // Red
            Spring::new(0.0, 30.0, 0.85),    // Drive
            Spring::new(0.0, 70.0, 0.7),     // Hands
            Spring::new(0.0, 120.0, 0.42),   // Grip
            Spring::new(0.0, 760.0, 0.58),   // GxL
            Spring::new(0.0, 760.0, 0.6),    // GyL
            Spring::new(0.0, 690.0, 0.58),   // GxR
            Spring::new(0.0, 690.0, 0.6),    // GyR
            Spring::new(0.0, 320.0, 0.8),    // WL
            Spring::new(0.0, 320.0, 0.8),    // WR
            Spring::new(0.0, 52.0, 0.62),    // Hx
            Spring::new(0.0, 72.0, 0.4),     // Hy
            Spring::new(0.0, 56.0, 0.55),    // Rot
            Spring::new(0.0, 90.0, 0.45),    // Pitch
            Spring::new(0.0, 58.0, 0.55),    // Ex
            Spring::new(0.0, 66.0, 0.5),     // Ey
            Spring::new(0.0, 56.0, 0.5),     // Er
            Spring::new(0.0, 9.0, 1.0),      // Steer
            Spring::new(0.0, 140.0, 0.55),   // PShades
            Spring::new(0.0, 140.0, 0.55),   // PQuest
            Spring::new(0.0, 140.0, 0.55),   // PBulb
            Spring::new(0.0, 140.0, 0.55),   // PNightcap
            Spring::new(0.0, 120.0, 0.6),    // PPhones
            Spring::new(0.0, 140.0, 0.55),   // PBeacon
            Spring::new(0.0, 160.0, 0.55),   // PWhistle
            Spring::new(0.0, 120.0, 0.6),    // PBuckle
        ];
        let mut model = Self {
            rng,
            springs,
            clock: 0.0,
            session: None,
            parts: Vec::new(),
            timers: Vec::new(),
            token: 0,
            oscs: Vec::new(),
            mood: Mood::Idle,
            engaged: false,
            signal: 0,
            steer: 0.0,
            dm: false,
            tremble: 0.0,
            sleep_stage: 0,
            attn: 1.0,
            idle_for: 0.0,
            stopped_for: 0.0,
            squeeze: false,
            shake: 0.0,
            event_until: 0.0,
            prio: 0,
            last_event: None,
            cooldown: HashMap::new(),
            pending: HashMap::new(),
            brake_until: 0.0,
            lane_phase: 0,
            bsm_side: 0,
            lead_move_for: 0.0,
            curve_for: 0.0,
            effort: 0.0,
            effort_side: 0,
            cutin: false,
            gas: false,
            slow_steer: false,
            handed_over: false,
            hands_off_until: 0.0,
            hazard: false,
            gear: String::new(),
            override_steer: false,
            set_speed: 0.0,
            music_on: false,
            beat_at: -1e9,
            speed_intro: true,
            beats: 0,
            sway: 1,
            music_quiet: 0.0,
            star_from: 0.0,
            star_until: 0.0,
            eye_shape: None,
            behavior: None,
            behavior_timer: 4.0,
            last_behaviors: Vec::new(),
            bump_timer: 3.0,
            blink: None,
            blink_timer: 1.4,
            blink_l: 0.0,
            blink_r: 0.0,
            target: (0.0, 0.0),
            gaze_timer: 0.6,
            micro: (0.0, 0.0),
            micro_timer: 0.0,
            path: None,
            hold: None,
            check_timer: 2.0,
            dm_look: 0,
            breath_phase: 0.0,
            breath: 0.0,
            tick_phase: 0.0,
            z_timer: 0.0,
        };
        model.reset();
        model
    }

    pub fn spring(&self, id: SpringId) -> &Spring {
        &self.springs[id as usize]
    }

    pub fn spring_mut(&mut self, id: SpringId) -> &mut Spring {
        &mut self.springs[id as usize]
    }

    pub fn reset(&mut self) {
        for id in RESET_SPRINGS {
            self.springs[id as usize].t = 0.0;
        }
        self.engaged = false;
        self.apply_mood(Mood::Idle);
        self.signal = 0;
        self.steer = 0.0;
        self.dm = false;
        self.tremble = 0.0;
        self.sleep_stage = 0;
        self.attn = 1.0;
        self.idle_for = 0.0;
        self.stopped_for = 0.0;
        self.squeeze = false;
        self.shake = 0.0;
        self.event_until = 0.0;
        self.prio = 0;
        self.last_event = None;
        self.cooldown.clear();
        self.pending.clear();
        self.brake_until = 0.0;
        self.lane_phase = 0;
        self.bsm_side = 0;
        self.lead_move_for = 0.0;
        self.curve_for = 0.0;
        self.effort = 0.0;
        self.effort_side = 0;
        self.cutin = false;
        self.gas = false;
        self.slow_steer = false;
        self.handed_over = false;
        self.hands_off_until = 0.0;
        self.hazard = false;
        self.gear.clear();
        self.override_steer = false;
        self.set_speed = 0.0;
        self.music_on = false;
        self.beat_at = -1e9;
        self.speed_intro = true;
        self.beats = 0;
        self.sway = 1;
        self.music_quiet = 0.0;
        self.star_from = 0.0;
        self.star_until = 0.0;
        self.eye_shape = None;
        self.behavior = None;
        self.behavior_timer = 4.0;
        self.last_behaviors.clear();
        self.bump_timer = 3.0;
        self.blink = None;
        self.blink_timer = 1.4;
        self.blink_l = 0.0;
        self.blink_r = 0.0;
        self.target = (0.0, 0.0);
        self.gaze_timer = 0.6;
        self.micro = (0.0, 0.0);
        self.micro_timer = 0.0;
        self.path = None;
        self.hold = None;
        self.check_timer = 2.0;
        self.dm_look = 0;
        self.breath_phase = 0.0;
        self.breath = 0.0;
        self.tick_phase = 0.0;
        self.z_timer = 0.0;
        self.parts.clear();
        self.timers.clear();
        self.oscs.clear();
        self.token = self.token.wrapping_add(1);
    }

    fn apply_mood(&mut self, mood: Mood) {
        self.mood = mood;
        for (id, value) in mood.targets() {
            self.springs[id as usize].t = value;
        }
        if self.engaged && mood.keep_green() {
            self.springs[SpringId::Green as usize].t = 0.6;
        }
    }

    pub fn rest_mood(&self) -> Mood {
        if self.engaged {
            Mood::Focus
        } else {
            Mood::Idle
        }
    }

    fn later(&mut self, sec: f64, action: TimerAction, keep: bool) {
        self.timers.push(Timer {
            at: self.clock + sec,
            action,
            token: if keep { None } else { Some(self.token) },
        });
    }

    fn cancel(&mut self) {
        self.token = self.token.wrapping_add(1);
    }

    fn run_timers(&mut self) {
        let mut i = 0;
        while i < self.timers.len() {
            if self.clock >= self.timers[i].at {
                let tm = self.timers.remove(i);
                if tm.token.is_none() || tm.token == Some(self.token) {
                    self.run_action(tm.action);
                }
            } else {
                i += 1;
            }
        }
    }

    pub fn kick(&mut self, id: SpringId, v: f64) {
        self.springs[id as usize].vel += v;
    }

    pub fn osc(&mut self, prop: SpringId, amp: f64, freq: f64, decay: f64) {
        self.oscs.push(Osc {
            prop,
            amp,
            freq,
            decay,
            t: 0.0,
        });
    }

    pub fn osc_offset(&self, prop: SpringId) -> f64 {
        self.oscs
            .iter()
            .filter(|o| o.prop == prop)
            .map(|o| o.amp * (o.t * o.freq * 2.0 * PI).sin() * (-o.decay * o.t).exp())
            .sum()
    }

    pub fn spawn(&mut self, particle: Particle) {
        self.parts.push(particle);
    }

    pub fn stars(&mut self, sec: f64) {
        self.star_from = self.clock;
        self.star_until = self.clock + sec;
    }

    pub fn wake(&mut self) {
        self.attn = 1.0;
        self.idle_for = 0.0;
    }

    pub fn look(&mut self, x: f64, y: f64, sec: f64) {
        self.hold = Some((x, y, self.clock + sec));
    }

    pub fn start_blink(&mut self, depth: f64, speed: f64, double: bool) {
        if self.blink.is_none() {
            let jitter = 0.86 + self.rng.next_f64() * 0.28;
            self.blink = Some(Blink {
                depth,
                speed: speed * jitter,
                double,
                t: 0.0,
            });
        }
    }

    fn sparkle(&mut self, n: usize) {
        for i in 0..n {
            let s = if i % 2 == 1 { 1.0 } else { -1.0 };
            let a = -PI / 2.0 + s * (0.3 + self.rng.next_f64() * 0.8);
            let sp = 60.0 + self.rng.next_f64() * 70.0;
            let mut p = Particle::new(
                ParticleKind::Spark,
                s * (100.0 + self.rng.next_f64() * 50.0),
                -46.0 - self.rng.next_f64() * 14.0,
            );
            p.vx = a.cos() * sp;
            p.vy = a.sin() * sp;
            p.life = 0.9 + self.rng.next_f64() * 0.5;
            p.size = 5.0 + self.rng.next_f64() * 6.0;
            p.phase = self.rng.next_f64() * 6.0;
            self.spawn(p);
        }
    }

    fn note(&mut self) {
        let mut p = Particle::new(ParticleKind::Note, 120.0 + self.rng.next_f64() * 60.0, -50.0);
        p.vx = 18.0 + self.rng.next_f64() * 14.0;
        p.vy = -40.0 - self.rng.next_f64() * 16.0;
        p.life = 1.6;
        p.size = 1.0 + self.rng.next_f64() * 0.3;
        p.phase = self.rng.next_f64() * 6.0;
        self.spawn(p);
    }

    fn heart(&mut self) {
        let mut p = Particle::new(
            ParticleKind::Heart,
            (self.rng.next_f64() - 0.5) * 140.0,
            -20.0,
        );
        p.vx = (self.rng.next_f64() - 0.5) * 24.0;
        p.vy = -46.0 - self.rng.next_f64() * 20.0;
        p.life = 1.4;
        p.size = 6.0 + self.rng.next_f64() * 4.0;
        self.spawn(p);
    }

    fn sweat(&mut self) {
        let count = self
            .parts
            .iter()
            .filter(|p| p.kind == ParticleKind::Sweat)
            .count();
        if count >= 2 {
            return;
        }
        let mut p = Particle::new(
            ParticleKind::Sweat,
            -186.0 + (self.rng.next_f64() - 0.5) * 28.0,
            -64.0 + (self.rng.next_f64() - 0.5) * 16.0,
        );
        p.vy = 18.0;
        p.life = 2.2;
        self.spawn(p);
    }

    fn update_set_speed(&mut self, speed: f64) {
        let speed = if speed > 0.0 && speed < 250.0 {
            speed
        } else {
            0.0
        };
        let shown_idx = self.parts.iter().position(|p| p.kind == ParticleKind::Speed);
        if !self.engaged {
            self.speed_intro = true;
        } else if speed != 0.0 && self.speed_intro {
            self.speed_intro = false;
            if shown_idx.is_none() {
                let mut p = Particle::new(ParticleKind::Speed, 0.0, 0.0);
                p.life = Self::SPEED_AFTER_ENGAGE_S + Self::SPEED_SHOW_S + 0.4;
                p.value = speed;
                p.direction = 0;
                p.delay = Self::SPEED_AFTER_ENGAGE_S;
                self.spawn(p);
            }
        } else if speed != 0.0 && self.set_speed != 0.0 && (speed - self.set_speed).abs() >= 0.5 {
            let up = if speed > self.set_speed { 1 } else { -1 };
            if let Some(idx) = shown_idx {
                let shown = &mut self.parts[idx];
                shown.prev = shown.value;
                shown.value = speed;
                shown.direction = up;
                shown.since = shown.age;
                shown.life = shown.age.max(shown.delay) + Self::SPEED_SHOW_S;
            } else {
                let mut p = Particle::new(ParticleKind::Speed, 0.0, 0.0);
                p.life = Self::SPEED_SHOW_S;
                p.value = speed;
                p.prev = self.set_speed;
                p.direction = up;
                self.spawn(p);
            }
        }
        self.set_speed = speed;
    }

    fn process_inputs(&mut self, dt: f64, inp: &FaceInputs) {
        if self.session != Some(inp.session) {
            self.session = Some(inp.session);
            self.reset();
            self.react(Event::Hello, 0.0);
        }
        self.steer = clamp(inp.steer_deg, -90.0, 90.0);
        let sig = if inp.left_blinker { -1 } else { 0 } + if inp.right_blinker { 1 } else { 0 };
        if sig != self.signal {
            self.signal = sig;
            self.on_signal(sig);
        }
        if inp.engaged != self.engaged {
            self.react(
                if inp.engaged {
                    Event::Engage
                } else {
                    Event::Disengage
                },
                0.0,
            );
        }
        if inp.dm_alert != self.dm {
            self.react(
                if inp.dm_alert {
                    Event::Dm
                } else {
                    Event::DmClear
                },
                0.0,
            );
        }
        let hard = inp.fcw || inp.a_ego < Self::HARD_BRAKE;
        if hard && self.clock >= self.brake_until {
            self.brake_until = self.clock + Self::BRAKE_COOLDOWN_S;
            self.react(Event::Brake, 0.0);
        }
        if inp.hazard && !self.hazard {
            self.want(Event::Hazard, 0.0, 2.0);
        }
        self.hazard = inp.hazard;
        if inp.gear != self.gear {
            if inp.gear == "reverse" {
                self.want(Event::Reverse, 0.0, 2.0);
            } else if inp.gear == "park"
                && matches!(
                    self.gear.as_str(),
                    "drive" | "reverse" | "sport" | "low" | "manumatic"
                )
            {
                self.want(Event::Park, 0.0, 2.0);
            }
            self.gear.clone_from(&inp.gear);
        }
        if inp.seatbelt_off && (inp.v_ego > 2.0 || self.engaged) {
            self.want(Event::Seatbelt, 0.0, 3.0);
        }
        self.update_set_speed(inp.set_speed);
        let stopped = inp.standstill || inp.v_ego.abs() < 0.1;
        self.stopped_for = if stopped { self.stopped_for + dt } else { 0.0 };
        if self.sleep_stage == 0
            && self.stopped_for > Self::DROWSY_AFTER_S
            && !self.dm
            && self.signal == 0
            && !inp.music_on
        {
            self.react(Event::Sleepy, 0.0);
        } else if self.sleep_stage != 0 && inp.v_ego > 0.5 {
            self.react(Event::Go, 0.0);
        }
        self.driving_events(dt, inp, stopped);
    }

    fn driving_events(&mut self, dt: f64, inp: &FaceInputs, stopped: bool) {
        if inp.lane_phase != self.lane_phase {
            if inp.lane_phase == 1 && self.lane_phase == 0 && inp.lane_dir != 0 {
                self.want(Event::LaneGo, f64::from(inp.lane_dir), 3.0);
            } else if inp.lane_phase == 0 {
                self.pending.remove(&Event::LaneGo);
                if self.lane_phase == 2 {
                    self.want(Event::LaneDone, 0.0, 2.5);
                }
            }
            self.lane_phase = inp.lane_phase;
        }
        let side = if self.signal < 0 && inp.blindspot_left {
            -1
        } else if self.signal > 0 && inp.blindspot_right {
            1
        } else {
            0
        };
        if side != 0 && self.bsm_side == 0 {
            self.want(Event::Bsm, f64::from(side), 1.5);
        } else if side == 0 {
            self.pending.remove(&Event::Bsm);
        }
        self.bsm_side = side;

        let moving_off =
            stopped && self.stopped_for > 1.5 && inp.lead_d > 0.0 && inp.lead_d < 35.0 && inp.lead_v > 1.0;
        self.lead_move_for = if moving_off {
            self.lead_move_for + dt
        } else {
            0.0
        };
        if self.lead_move_for >= 0.4 && self.lead_move_for - dt < 0.4 {
            self.want(Event::LeadGo, 0.0, 2.0);
        }

        if inp.override_steer
            && !self.override_steer
            && self.engaged
            && inp.v_ego > 3.0
            && self.signal == 0
            && inp.lane_phase == 0
        {
            self.want(Event::Override, 0.0, 1.0);
        }
        self.override_steer = inp.override_steer;

        let torque = if self.engaged {
            inp.steer_torque.abs()
        } else {
            0.0
        };
        let target = clamp(
            (torque - Self::EFFORT_FROM) / (Self::EFFORT_FULL - Self::EFFORT_FROM),
            0.0,
            1.0,
        );
        let tau = if target > self.effort { 0.25 } else { 0.6 };
        self.effort += (target - self.effort) * (1.0 - (-dt / tau).exp());
        if torque > 0.05 {
            self.effort_side = if inp.steer_torque > 0.0 { 1 } else { -1 };
        }

        if inp.cutin && !self.cutin && inp.v_ego > 0.5 {
            self.want(Event::Cutin, 0.0, 2.5);
        }
        self.cutin = inp.cutin;

        if inp.slow_steer && !self.slow_steer && self.engaged {
            self.pending.remove(&Event::SteerBack);
            self.want(Event::SlowSteer, 0.0, 2.5);
        } else if !inp.slow_steer && self.slow_steer {
            self.pending.remove(&Event::SlowSteer);
            if self.handed_over && self.engaged {
                self.want(Event::SteerBack, 0.0, 1.5);
            }
            self.handed_over = false;
        }
        self.slow_steer = inp.slow_steer;

        if inp.gas && !self.gas && self.engaged && inp.v_ego > 2.0 && self.signal == 0 {
            self.want(Event::Gas, 0.0, 1.0);
        }
        self.gas = inp.gas;

        if inp.v_ego > 8.0 && inp.lat_accel.abs() > Self::CURVE_ACCEL {
            self.curve_for += dt;
            if self.curve_for >= Self::CURVE_HOLD_S && self.curve_for - dt < Self::CURVE_HOLD_S {
                let dir = if inp.lat_accel > 0.0 { 1.0 } else { -1.0 };
                self.want(Event::Curve, dir, 2.0);
            }
        } else {
            self.curve_for = 0.0;
        }

        let mut queued: Vec<Event> = self.pending.keys().copied().collect();
        queued.sort_by_key(|e| (-e.prio(), *e as usize));
        for name in queued {
            if let Some(&(until, arg)) = self.pending.get(&name) {
                if self.clock > until || self.event(name, arg) {
                    self.pending.remove(&name);
                }
            }
        }
    }

    fn process_music(&mut self, dt: f64, inp: &FaceInputs) {
        let mut free = self.signal == 0
            && !self.dm
            && self.sleep_stage == 0
            && self.clock >= self.event_until
            && self.behavior.is_none()
            && self.effort < 0.2
            && matches!(
                self.mood,
                Mood::Idle | Mood::Focus | Mood::Vibe | Mood::Contact | Mood::Curious | Mood::Think
            );
        if inp.music_on && self.sleep_stage != 0 {
            self.cancel();
            self.sleep_stage = 0;
            self.stopped_for = 0.0;
            self.wake();
            let rest = self.rest_mood();
            self.apply_mood(rest);
            self.start_blink(1.0, 1.0, true);
            free = self.clock >= self.event_until
                && self.behavior.is_none()
                && self.signal == 0
                && !self.dm;
        }
        self.music_on = inp.music_on;
        if inp.music_on {
            self.music_quiet = 0.0;
            if free {
                if self.mood != Mood::Vibe {
                    self.apply_mood(Mood::Vibe);
                }
                for &strength in &inp.music_beats {
                    self.on_beat(strength, inp.music_period);
                }
            }
        } else if self.mood == Mood::Vibe && self.behavior.is_none() {
            self.music_quiet += dt;
            if self.music_quiet > 3.0 {
                self.springs[SpringId::Ex as usize].t = 0.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                let rest = self.rest_mood();
                self.apply_mood(rest);
            }
        }
    }

    fn on_beat(&mut self, strength: f64, period: f64) {
        self.beats += 1;
        self.beat_at = self.clock;
        let down = self.beats % 4 == 1;
        self.kick(
            SpringId::Hy,
            100.0 + 90.0 * strength + if down { 80.0 } else { 0.0 },
        );
        if self.beats % 2 == 0 {
            self.sway = -self.sway;
            self.springs[SpringId::Ex as usize].t = f64::from(self.sway) * 18.0;
            self.springs[SpringId::Er as usize].t = f64::from(self.sway) * 6.0;
        }
        if down {
            self.note();
            if self.rng.next_f64() < 0.5 {
                self.note();
            }
        }
        if down && self.rng.next_f64() < 0.25 {
            self.springs[SpringId::Up as usize].t = 0.97;
            self.springs[SpringId::Smile as usize].t = 1.0;
            self.later(period * 0.9, TimerAction::VibeEyesOpen, true);
        } else if self.rng.next_f64() < 0.12 {
            self.start_blink(1.0, 1.3, false);
        }
    }

    pub fn want(&mut self, name: Event, arg: f64, within: f64) {
        self.pending.insert(name, (self.clock + within, arg));
    }

    pub fn event(&mut self, name: Event, arg: f64) -> bool {
        let prio = name.prio();
        if self.clock < *self.cooldown.get(&name).unwrap_or(&-1.0) {
            return false;
        }
        if (self.dm && prio < 5) || (self.sleep_stage == 2 && !name.wakes()) {
            return false;
        }
        if self.clock < self.event_until && prio <= self.prio {
            return false;
        }
        self.cooldown.insert(name, self.clock + name.cooldown());
        self.react(name, arg);
        true
    }

    fn on_signal(&mut self, sig: i32) {
        self.gaze_timer = 0.0;
        self.check_timer = 1.6;
        self.wake();
        self.start_blink(1.0, 1.2, false);
        if sig != 0 {
            self.springs[SpringId::Ex as usize].t = f64::from(sig) * 36.0;
            self.springs[SpringId::Er as usize].t = f64::from(sig) * 7.0;
            self.kick(SpringId::Hx, f64::from(sig) * 160.0);
        } else {
            self.springs[SpringId::Ex as usize].t = 0.0;
            self.springs[SpringId::Er as usize].t = 0.0;
        }
    }

    pub fn react(&mut self, name: Event, arg: f64) {
        self.cancel();
        if name.cuts_speed() {
            for p in &mut self.parts {
                if p.kind == ParticleKind::Speed {
                    p.life = if p.age < p.delay {
                        p.age
                    } else {
                        p.life.min(p.age + 0.3)
                    };
                }
            }
        }
        self.prio = name.prio();
        self.last_event = Some(name);
        self.squeeze = false;
        self.behavior = None;
        self.path = None;
        self.hold = None;
        self.eye_shape = None;
        for id in [
            SpringId::Ey,
            SpringId::WL,
            SpringId::WR,
            SpringId::Pitch,
            SpringId::PShades,
            SpringId::PQuest,
            SpringId::PBulb,
            SpringId::PBuckle,
        ] {
            self.springs[id as usize].t = 0.0;
        }
        if self.signal == 0 {
            self.springs[SpringId::Ex as usize].t = 0.0;
            self.springs[SpringId::Er as usize].t = 0.0;
        }
        match name {
            Event::Engage => {
                self.engaged = true;
                self.sleep_stage = 0;
                self.wake();
                self.event_until = self.clock + 1.8;
                self.blink_timer = self.blink_timer.max(1.3);
                self.behavior_timer = 2.5;
                self.springs[SpringId::H as usize].t = 102.0;
                self.springs[SpringId::W as usize].t = 100.0;
                self.springs[SpringId::Pitch as usize].t = -0.02;
                self.kick(SpringId::Hy, 120.0);
                self.later(0.13, TimerAction::EngageHop, false);
                self.later(0.48, TimerAction::EngageLand, false);
                self.later(1.05, TimerAction::BlinkSlow(0.5), false);
                self.later(1.65, TimerAction::EngageSettle, false);
            }
            Event::Disengage => {
                self.engaged = false;
                self.wake();
                self.event_until = self.clock + 1.6;
                self.apply_mood(Mood::Sigh);
                self.springs[SpringId::Ey as usize].t = 12.0;
                self.springs[SpringId::Pitch as usize].t = -0.07;
                self.kick(SpringId::Hy, 140.0);
                self.later(0.25, TimerAction::DisengageSweat, false);
                self.later(0.9, TimerAction::DisengageRecover, false);
                self.later(1.3, TimerAction::DisengageSettle, false);
            }
            Event::Brake => {
                self.sleep_stage = 0;
                self.wake();
                self.event_until = self.clock + 2.3;
                self.springs[SpringId::H as usize].t = 66.0;
                self.springs[SpringId::W as usize].t = 108.0;
                self.springs[SpringId::Up as usize].t = 0.34;
                self.springs[SpringId::Pitch as usize].t = -0.06;
                self.kick(SpringId::Hy, 170.0);
                self.later(0.08, TimerAction::BrakePop, false);
                self.later(0.55, TimerAction::ClearTremble, false);
                self.later(0.85, TimerAction::BrakeDip, false);
                self.later(1.35, TimerAction::BrakeSigh, false);
                self.later(2.1, TimerAction::RestAndBlink, false);
            }
            Event::Dm => {
                self.dm = true;
                self.sleep_stage = 0;
                self.wake();
                self.apply_mood(Mood::Worried);
                self.tremble = 1.0;
                self.dm_look = 0;
                self.gaze_timer = 0.0;
                self.springs[SpringId::Ex as usize].t = -28.0;
                self.springs[SpringId::Er as usize].t = -7.0;
                self.sweat();
                self.start_blink(1.0, 1.0, false);
                self.kick(SpringId::Hx, -160.0);
            }
            Event::DmClear => {
                self.dm = false;
                self.tremble = 0.0;
                self.wake();
                self.event_until = self.clock + 1.0;
                self.apply_mood(Mood::Sigh);
                self.kick(SpringId::Hy, -90.0);
                for i in 0..3 {
                    self.later(0.1 + (i as f64) * 0.16, TimerAction::DmClearPuff(i), false);
                }
                self.later(0.85, TimerAction::RestAndBlink, false);
            }
            Event::Sleepy => {
                self.sleep_stage = 1;
                self.tremble = 0.0;
                self.apply_mood(Mood::Drowsy);
                self.later(1.0, TimerAction::SleepNod, false);
                self.later(3.2, TimerAction::SleepYawn, false);
                self.later(5.4, TimerAction::SleepNod, false);
                self.later(7.3, TimerAction::SleepFallAsleep, false);
            }
            Event::Go => {
                self.sleep_stage = 0;
                self.wake();
                self.event_until = self.clock + 2.6;
                self.apply_mood(Mood::Surprised);
                self.kick(SpringId::Hy, -480.0);
                let mut bang = Particle::new(ParticleKind::Bang, 196.0, -84.0);
                bang.life = 1.4;
                self.spawn(bang);
                self.shake = self.shake.max(5.0);
                self.later(0.32, TimerAction::GoLookLeft, false);
                self.later(0.58, TimerAction::GoLookRight, false);
                self.later(0.84, TimerAction::GoShake, false);
                self.later(1.2, TimerAction::DoubleBlink(1.2), false);
                self.later(1.55, TimerAction::GoHappy, false);
                self.later(2.4, TimerAction::ApplyRestMood, false);
            }
            other => self.react_driving(other, arg),
        }
    }

    fn glad(&mut self) {
        self.apply_mood(Mood::Happy);
        if !self.engaged {
            self.springs[SpringId::Green as usize].t = 0.0;
        }
    }

    fn settle(&mut self) {
        for id in [
            SpringId::Ey,
            SpringId::Pitch,
            SpringId::WL,
            SpringId::WR,
            SpringId::PQuest,
        ] {
            self.springs[id as usize].t = 0.0;
        }
        self.springs[SpringId::Ex as usize].t = f64::from(self.signal) * 36.0;
        self.springs[SpringId::Er as usize].t = f64::from(self.signal) * 7.0;
        self.squeeze = false;
        if !self.dm {
            self.tremble = 0.0;
            if self.sleep_stage == 0 {
                let rest = self.rest_mood();
                self.apply_mood(rest);
            }
        }
        self.start_blink(1.0, 1.0, false);
    }

    fn react_driving(&mut self, name: Event, arg: f64) {
        let d_int = if (arg as i32) != 0 { arg as i32 } else { 1 };
        let d = f64::from(d_int);
        if name.wakes() || matches!(name, Event::Bsm | Event::Cutin) {
            self.sleep_stage = 0;
            self.stopped_for = 0.0;
            self.wake();
        }
        if self.sleep_stage == 0 {
            let rest = self.rest_mood();
            self.apply_mood(rest);
        }
        match name {
            Event::Hello => {
                self.event_until = self.clock + 2.2;
                self.springs[SpringId::Up as usize].v = 1.0;
                self.springs[SpringId::Up as usize].t = 1.0;
                self.later(0.35, TimerAction::HelloHalfOpen, false);
                self.later(0.75, TimerAction::HelloGlad, false);
                self.later(1.1, TimerAction::Kick(SpringId::Hy, 120.0), false);
                self.later(1.6, TimerAction::Settle, false);
            }
            Event::LaneGo => {
                self.event_until = self.clock + 1.6;
                self.springs[SpringId::W as usize].t = 112.0;
                self.springs[SpringId::H as usize].t = 92.0;
                self.springs[SpringId::Up as usize].t = 0.16;
                self.springs[SpringId::Tilt as usize].t = 0.22;
                self.springs[SpringId::Low as usize].t = 0.08;
                self.springs[SpringId::Ex as usize].t = d * 34.0;
                self.springs[SpringId::Er as usize].t = d * 8.0;
                self.look(d * 0.95, -0.05, 1.1);
                self.kick(SpringId::Hx, d * 200.0);
                for i in 0..4 {
                    self.later(
                        (i as f64) * 0.09,
                        TimerAction::LaneStreak { i, d: d_int },
                        false,
                    );
                }
                self.later(1.15, TimerAction::LaneSettle(d), false);
                self.later(1.5, TimerAction::Settle, false);
            }
            Event::LaneDone => {
                self.event_until = self.clock + 1.3;
                self.glad();
                self.springs[SpringId::Blush as usize].t = 0.4;
                self.kick(SpringId::Hy, -150.0);
                self.later(0.2, TimerAction::Sparkle(2), false);
                self.later(0.3, TimerAction::Kick(SpringId::Hy, 110.0), false);
                self.later(0.48, TimerAction::Kick(SpringId::Hy, -90.0), false);
                self.later(1.1, TimerAction::Settle, false);
            }
            Event::Bsm => {
                self.event_until = self.clock + 2.0;
                self.springs[SpringId::W as usize].t = 112.0;
                self.springs[SpringId::H as usize].t = 132.0;
                self.springs[SpringId::Up as usize].t = 0.0;
                self.springs[SpringId::Tilt as usize].t = -0.3;
                self.springs[SpringId::Smile as usize].t = -0.2;
                self.springs[SpringId::Amber as usize].t = 0.8;
                self.springs[SpringId::Ex as usize].t = -d * 34.0;
                self.springs[SpringId::Er as usize].t = -d * 7.0;
                self.look(d * 1.1, -0.05, 0.9);
                self.kick(SpringId::Hx, -d * 260.0);
                self.kick(SpringId::Hy, 120.0);
                self.springs[SpringId::Red as usize].t = 0.7;
                let mut bang = Particle::new(ParticleKind::Bang, d * 206.0, -70.0);
                bang.life = 1.3;
                self.spawn(bang);
                self.later(0.45, TimerAction::BsmShake, false);
                self.later(1.6, TimerAction::BsmSettle, false);
            }
            Event::LeadGo => {
                self.event_until = self.clock + 1.9;
                self.springs[SpringId::W as usize].t = 110.0;
                self.springs[SpringId::H as usize].t = 136.0;
                self.springs[SpringId::Up as usize].t = 0.0;
                self.look(0.0, -0.3, 0.9);
                self.kick(SpringId::Hy, -260.0);
                let mut bang = Particle::new(ParticleKind::Bang, 196.0, -84.0);
                bang.life = 1.2;
                self.spawn(bang);
                self.later(0.55, TimerAction::LeadGoLean, false);
                self.later(0.9, TimerAction::DoubleBlink(1.2), false);
                self.later(1.5, TimerAction::Settle, false);
            }
            Event::Cutin => {
                self.event_until = self.clock + 1.4;
                self.springs[SpringId::W as usize].t = 104.0;
                self.springs[SpringId::H as usize].t = 124.0;
                self.springs[SpringId::Up as usize].t = 0.0;
                self.springs[SpringId::Pitch as usize].t = -0.07;
                self.kick(SpringId::Hy, 220.0);
                self.look(0.3, -0.25, 0.8);
                self.start_blink(1.0, 1.8, true);
                self.later(0.5, TimerAction::CutinRecover, false);
                self.later(1.1, TimerAction::Settle, false);
            }
            Event::Gas => {
                self.event_until = self.clock + 1.8;
                self.apply_mood(Mood::Curious);
                self.springs[SpringId::Green as usize].t = if self.engaged { 0.9 } else { 0.0 };
                self.springs[SpringId::Er as usize].t = -8.0;
                self.springs[SpringId::Ex as usize].t = -14.0;
                self.springs[SpringId::PQuest as usize].t = 1.0;
                self.look(-0.65, 0.22, 1.0);
                self.later(1.1, TimerAction::GasClearQuest, false);
                self.later(1.5, TimerAction::Settle, false);
            }
            Event::SlowSteer => {
                self.event_until = self.clock + 2.2;
                self.handed_over = true;
                self.apply_mood(Mood::Contact);
                self.springs[SpringId::Green as usize].t = Self::SLOW_GREEN;
                self.springs[SpringId::Blush as usize].t = 0.2;
                self.springs[SpringId::Er as usize].t = -6.0;
                self.springs[SpringId::Ex as usize].t = -16.0;
                self.look(-0.62, 0.2, 1.4);
                self.later(0.25, TimerAction::SlowSteerBow, false);
                self.later(0.7, TimerAction::SlowSteerUnbow, false);
                self.later(1.5, TimerAction::SlowSteerForward, false);
                self.later(2.0, TimerAction::Settle, false);
            }
            Event::SteerBack => {
                self.event_until = self.clock + 1.2;
                self.springs[SpringId::H as usize].t = 118.0;
                self.springs[SpringId::W as usize].t = 104.0;
                self.look(0.0, -0.1, 0.5);
                self.kick(SpringId::Hy, -220.0);
                self.later(0.15, TimerAction::Sparkle(2), false);
                self.later(0.35, TimerAction::Kick(SpringId::Hy, 110.0), false);
                self.later(1.0, TimerAction::Settle, false);
            }
            Event::Curve => {
                self.event_until = self.clock + 1.8;
                self.springs[SpringId::W as usize].t = 112.0;
                self.springs[SpringId::H as usize].t = 128.0;
                self.springs[SpringId::MO as usize].t = 0.45;
                self.springs[SpringId::Ex as usize].t = d * 30.0;
                self.springs[SpringId::Er as usize].t = d * 8.0;
                self.kick(SpringId::Hx, d * 220.0);
                for i in 0..3 {
                    self.later(
                        (i as f64) * 0.12,
                        TimerAction::CurveWind { i, d: d_int },
                        false,
                    );
                }
                self.later(0.6, TimerAction::CurveGlad, false);
                self.later(1.5, TimerAction::Settle, false);
            }
            Event::Seatbelt => {
                self.event_until = self.clock + 2.6;
                self.apply_mood(Mood::Worried);
                self.springs[SpringId::PBuckle as usize].t = 1.0;
                self.later(2.3, TimerAction::SetTarget(SpringId::PBuckle, 0.0), false);
                self.springs[SpringId::Ex as usize].t = -20.0;
                self.springs[SpringId::Er as usize].t = -6.0;
                self.look(-0.8, 0.1, 1.6);
                self.kick(SpringId::Hx, -150.0);
                self.later(0.6, TimerAction::Kick(SpringId::Hy, -90.0), false);
                self.later(1.0, TimerAction::Kick(SpringId::Hy, -90.0), false);
                self.later(2.4, TimerAction::Settle, false);
            }
            Event::Reverse => {
                self.event_until = self.clock + 2.4;
                self.springs[SpringId::Up as usize].t = 0.12;
                self.springs[SpringId::H as usize].t = 102.0;
                self.springs[SpringId::Pitch as usize].t = -0.04;
                self.look(0.0, 0.8, 1.6);
                for i in 0..4 {
                    self.later(0.25 + (i as f64) * 0.45, TimerAction::ReverseBeep, false);
                }
                self.later(2.2, TimerAction::Settle, false);
            }
            Event::Park => {
                self.event_until = self.clock + 2.6;
                self.glad();
                self.kick(SpringId::Hy, -120.0);
                self.later(1.6, TimerAction::ParkSigh, false);
                self.later(2.4, TimerAction::Settle, false);
            }
            Event::Hazard => {
                self.event_until = self.clock + 2.4;
                self.apply_mood(Mood::Worried);
                self.springs[SpringId::Red as usize].t = 0.35;
                self.tremble = 0.3;
                self.look(0.0, -0.15, 1.2);
                self.later(2.2, TimerAction::Settle, false);
            }
            Event::Override => {
                self.event_until = self.clock + 1.6;
                self.hands_off_until = self.clock + 1.4;
                self.apply_mood(Mood::Contact);
                self.springs[SpringId::Green as usize].t = if self.engaged { 0.9 } else { 0.0 };
                self.springs[SpringId::Ex as usize].t = -12.0;
                self.springs[SpringId::Er as usize].t = -4.0;
                self.look(-0.6, 0.15, 0.9);
                self.kick(SpringId::Hy, -70.0);
                self.later(1.4, TimerAction::Settle, false);
            }
            _ => {}
        }
    }

    fn end_behavior(&mut self) {
        self.behavior = None;
        self.path = None;
        self.hold = None;
        self.eye_shape = None;
        self.squeeze = false;
        for id in [
            SpringId::Ex,
            SpringId::Ey,
            SpringId::Er,
            SpringId::WL,
            SpringId::WR,
            SpringId::Pitch,
            SpringId::PShades,
            SpringId::PQuest,
            SpringId::PBulb,
        ] {
            self.springs[id as usize].t = 0.0;
        }
        if self.signal != 0 {
            self.on_signal(self.signal);
        }
        if self.sleep_stage == 0 && !self.dm {
            let rest = self.rest_mood();
            self.apply_mood(rest);
        }
    }

    fn sigh(&mut self) {
        self.apply_mood(Mood::Sigh);
        self.kick(SpringId::Hy, 90.0);
        self.springs[SpringId::Pitch as usize].t = -0.03;
        self.later(0.95, TimerAction::SighFinish, false);
    }

    pub fn run_behavior(&mut self, name: Behavior) {
        self.behavior = Some(name);
        match name {
            Behavior::Curious => {
                self.apply_mood(Mood::Curious);
                let s = if self.rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
                self.springs[SpringId::Er as usize].t = s * 11.0;
                self.springs[SpringId::Ex as usize].t = s * 18.0;
                self.kick(SpringId::Hy, -60.0);
                self.start_blink(1.0, 1.0, false);
                self.later(0.25, TimerAction::SetTarget(SpringId::PQuest, 1.0), false);
                self.later(1.8, TimerAction::EndBehavior, false);
            }
            Behavior::Contact => {
                self.apply_mood(Mood::Contact);
                self.look(-0.06, 0.12, 1.9);
                self.later(0.35, TimerAction::BlinkSlow(0.45), false);
                self.later(2.0, TimerAction::EndBehavior, false);
            }
            Behavior::Wink => {
                let side = if self.rng.next_f64() < 0.5 {
                    SpringId::WL
                } else {
                    SpringId::WR
                };
                self.apply_mood(Mood::Contact);
                self.look(-0.05, 0.1, 1.3);
                self.springs[SpringId::Er as usize].t = if side == SpringId::WL { -5.0 } else { 5.0 };
                self.later(0.28, TimerAction::WinkClose(side), false);
                self.later(0.68, TimerAction::SetTarget(side, 0.0), false);
                self.later(1.4, TimerAction::EndBehavior, false);
            }
            Behavior::Pursuit => {
                let side = if self.rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
                let dur = 2.4 + self.rng.next_f64() * 0.8;
                self.path = Some(GazePath {
                    t0: self.clock,
                    dur,
                    kind: PathKind::Pursuit { side },
                    head: 34.0,
                    done: PathDone::BlinkAndEndBehavior,
                });
            }
            Behavior::Think => {
                self.apply_mood(Mood::Think);
                self.look(-0.45, -0.55, 1.3);
                self.springs[SpringId::Er as usize].t = -7.0;
                self.springs[SpringId::Ex as usize].t = -10.0;
                self.later(1.3, TimerAction::ThinkIdea, false);
                self.later(2.5, TimerAction::BlinkAndEndBehavior, false);
            }
            Behavior::Scan => {
                self.path = Some(GazePath {
                    t0: self.clock,
                    dur: 2.8,
                    kind: PathKind::Scan,
                    head: 42.0,
                    done: PathDone::EndBehavior,
                });
            }
            Behavior::Mirror => {
                self.look(-1.08, -0.08, 0.5);
                self.springs[SpringId::Ex as usize].t = -22.0;
                self.later(0.55, TimerAction::MirrorRight, false);
                self.later(1.15, TimerAction::MirrorCenter, false);
                self.later(1.45, TimerAction::EndBehavior, false);
            }
            Behavior::Peek => {
                let s = if self.rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
                self.springs[SpringId::Ex as usize].t = s * 125.0;
                self.springs[SpringId::Er as usize].t = s * 9.0;
                self.look(s * 1.08, -0.05, 1.5);
                self.later(1.55, TimerAction::PeekReturn, false);
                self.later(2.0, TimerAction::EndBehavior, false);
            }
            Behavior::Shy => {
                self.apply_mood(Mood::Shy);
                self.look(0.55, 0.62, 1.7);
                self.springs[SpringId::Er as usize].t = 10.0;
                self.springs[SpringId::Ex as usize].t = 18.0;
                self.later(1.9, TimerAction::EndBehavior, false);
            }
            Behavior::Giggle => {
                self.apply_mood(Mood::Happy);
                if !self.engaged {
                    self.springs[SpringId::Green as usize].t = 0.0;
                }
                for i in 0..3 {
                    self.later((i as f64) * 0.2, TimerAction::GiggleHop, false);
                }
                self.later(1.2, TimerAction::EndBehavior, false);
            }
            Behavior::Hum => {
                self.apply_mood(Mood::Vibe);
                for i in 0..6 {
                    let sgn = if i % 2 == 1 { -1.0 } else { 1.0 };
                    self.later(
                        (i as f64) * 0.45,
                        TimerAction::HumStep {
                            sgn,
                            note: i % 2 == 0,
                        },
                        false,
                    );
                }
                self.later(2.9, TimerAction::EndBehavior, false);
            }
            Behavior::Stretch => {
                self.apply_mood(Mood::Stretch);
                self.springs[SpringId::Ey as usize].t = -14.0;
                self.springs[SpringId::Pitch as usize].t = 0.07;
                self.osc(SpringId::Rot, 3.0, 0.8, 1.2);
                self.later(1.35, TimerAction::StretchRelease, false);
                self.later(2.0, TimerAction::BlinkAndEndBehavior, false);
            }
            Behavior::Roll => {
                self.apply_mood(Mood::Bored);
                self.path = Some(GazePath {
                    t0: self.clock,
                    dur: 1.3,
                    kind: PathKind::Roll,
                    head: 10.0,
                    done: PathDone::Sigh,
                });
            }
            Behavior::Cool => {
                self.springs[SpringId::PShades as usize].t = 1.0;
                self.springs[SpringId::Er as usize].t = -4.0;
                self.later(0.5, TimerAction::Kick(SpringId::Hy, -100.0), false);
                self.later(2.6, TimerAction::SetTarget(SpringId::PShades, 0.0), false);
                self.later(3.1, TimerAction::EndBehavior, false);
            }
            Behavior::Love => {
                self.apply_mood(Mood::Contact);
                self.eye_shape = Some(EyeShape::Heart);
                self.springs[SpringId::Blush as usize].t = 0.85;
                self.kick(SpringId::Hy, -90.0);
                for i in 0..4 {
                    self.later((i as f64) * 0.35, TimerAction::SpawnHeart, false);
                }
                self.later(1.9, TimerAction::ClearEyeShape, false);
                self.later(2.1, TimerAction::EndBehavior, false);
            }
            Behavior::Sneeze => {
                self.apply_mood(Mood::Ah);
                self.springs[SpringId::Ey as usize].t = -6.0;
                self.springs[SpringId::Er as usize].t = -4.0;
                self.later(0.5, TimerAction::SneezeBuild, false);
                self.later(0.95, TimerAction::SneezeChoo, false);
                self.later(1.28, TimerAction::SneezeRecover, false);
                self.later(1.65, TimerAction::DoubleBlink(1.0), false);
                self.later(2.5, TimerAction::EndBehavior, false);
            }
            Behavior::Sigh => {
                self.sigh();
            }
            Behavior::Nod => {
                self.springs[SpringId::Up as usize].t = 0.2;
                for i in 0..2 {
                    self.later(
                        0.12 + (i as f64) * 0.3,
                        TimerAction::Kick(SpringId::Hy, 150.0),
                        false,
                    );
                }
                self.later(0.95, TimerAction::EndBehavior, false);
            }
            Behavior::Sign => {
                self.look(0.55, -0.6, 0.75);
                self.springs[SpringId::Ex as usize].t = 10.0;
                self.springs[SpringId::Ey as usize].t = -5.0;
                self.springs[SpringId::Er as usize].t = 3.0;
                self.later(0.8, TimerAction::SignReturn, false);
                self.later(1.25, TimerAction::EndBehavior, false);
            }
            Behavior::Lane => {
                self.path = Some(GazePath {
                    t0: self.clock,
                    dur: 2.4,
                    kind: PathKind::Lane,
                    head: 8.0,
                    done: PathDone::EndBehavior,
                });
                for i in 0..5 {
                    self.later(
                        (i as f64) * 0.48,
                        TimerAction::Kick(SpringId::Hy, 45.0),
                        false,
                    );
                }
            }
            Behavior::Cruise => {
                for i in 0..4 {
                    let sgn = if i % 2 == 1 { -1.0 } else { 1.0 };
                    self.later((i as f64) * 0.7, TimerAction::CruiseStep(sgn), false);
                }
                self.later(2.9, TimerAction::EndBehavior, false);
            }
            Behavior::Proud => {
                self.apply_mood(Mood::Happy);
                self.kick(SpringId::Hy, -160.0);
                self.later(0.34, TimerAction::Kick(SpringId::Hy, 90.0), false);
                self.later(1.1, TimerAction::EndBehavior, false);
            }
            Behavior::Lockin => {
                self.springs[SpringId::Up as usize].t = 0.3;
                self.springs[SpringId::Tilt as usize].t = 0.3;
                self.springs[SpringId::Pitch as usize].t = 0.04;
                self.look(0.0, -0.05, 1.6);
                self.later(1.7, TimerAction::EndBehavior, false);
            }
            Behavior::Driver => {
                self.apply_mood(Mood::Contact);
                self.look(-0.6, 0.15, 0.9);
                self.springs[SpringId::Ex as usize].t = -14.0;
                self.later(0.4, TimerAction::BlinkSlow(0.6), false);
                self.later(1.0, TimerAction::DriverReturn, false);
                self.later(1.5, TimerAction::EndBehavior, false);
            }
        }
    }

    fn run_action(&mut self, action: TimerAction) {
        match action {
            TimerAction::VibeEyesOpen => {
                if self.mood == Mood::Vibe {
                    self.springs[SpringId::Up as usize].t = 0.1;
                    self.springs[SpringId::Smile as usize].t = 0.55;
                }
            }
            TimerAction::EngageHop => {
                self.apply_mood(Mood::Happy);
                self.kick(SpringId::Hy, -250.0);
                self.springs[SpringId::Pitch as usize].t = 0.015;
                self.sparkle(5);
                self.stars(0.7);
            }
            TimerAction::EngageLand => {
                self.kick(SpringId::Hy, 130.0);
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.osc(SpringId::Rot, 2.6, 2.4, 3.0);
            }
            TimerAction::BlinkSlow(speed) => {
                self.start_blink(1.0, speed, false);
            }
            TimerAction::EngageSettle => {
                self.apply_mood(Mood::Focus);
                self.start_blink(1.0, 1.0, false);
            }
            TimerAction::DisengageSweat => {
                let mut p = Particle::new(ParticleKind::Sweat, -110.0, 10.0);
                p.vy = 28.0;
                p.life = 1.3;
                self.spawn(p);
            }
            TimerAction::DisengageRecover => {
                self.springs[SpringId::Ey as usize].t = 0.0;
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.kick(SpringId::Hy, -120.0);
            }
            TimerAction::DisengageSettle => {
                let rest = self.rest_mood();
                self.apply_mood(rest);
                self.start_blink(1.0, 0.8, false);
            }
            TimerAction::BrakePop => {
                self.apply_mood(Mood::Surprised);
                self.springs[SpringId::Red as usize].t = 1.0;
                self.springs[SpringId::Flash as usize].t = 0.25;
                self.kick(SpringId::Hy, -440.0);
                self.springs[SpringId::Pitch as usize].t = 0.17;
                let mut bang = Particle::new(ParticleKind::Bang, 196.0, -84.0);
                bang.life = 1.4;
                self.spawn(bang);
                let mut skid = Particle::new(ParticleKind::Skid, 0.0, 96.0);
                skid.life = 0.9;
                self.spawn(skid);
                self.shake = self.shake.max(9.0);
                self.tremble = 0.6;
            }
            TimerAction::ClearTremble => {
                self.tremble = 0.0;
            }
            TimerAction::BrakeDip => {
                self.springs[SpringId::Pitch as usize].t = -0.03;
                self.kick(SpringId::Hy, 60.0);
            }
            TimerAction::BrakeSigh => {
                self.apply_mood(Mood::Sigh);
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.kick(SpringId::Hy, 110.0);
            }
            TimerAction::RestAndBlink => {
                let rest = self.rest_mood();
                self.apply_mood(rest);
                self.start_blink(1.0, 1.0, false);
            }
            TimerAction::DmClearPuff(i) => {
                let mut p = Particle::new(ParticleKind::Puff, 26.0 + (i as f64) * 6.0, 62.0);
                p.vx = 46.0;
                p.vy = -16.0;
                p.life = 1.0;
                p.size = 1.0 - (i as f64) * 0.2;
                self.spawn(p);
            }
            TimerAction::SleepNod => {
                if self.sleep_stage != 1 {
                    return;
                }
                self.springs[SpringId::Up as usize].t = 0.92;
                self.springs[SpringId::Er as usize].t = 6.0;
                self.kick(SpringId::Hy, 220.0);
                self.later(0.65, TimerAction::SleepNodRecover, false);
                self.later(1.0, TimerAction::SleepNodSettle, false);
            }
            TimerAction::SleepNodRecover => {
                if self.sleep_stage == 1 {
                    self.springs[SpringId::Up as usize].t = 0.45;
                    self.kick(SpringId::Hy, -300.0);
                    self.springs[SpringId::Er as usize].t = 0.0;
                    self.start_blink(1.0, 1.4, false);
                }
            }
            TimerAction::SleepNodSettle => {
                if self.sleep_stage == 1 {
                    self.springs[SpringId::Up as usize].t = 0.55;
                }
            }
            TimerAction::SleepYawn => {
                if self.sleep_stage != 1 {
                    return;
                }
                self.springs[SpringId::H as usize].t = 112.0;
                self.springs[SpringId::Up as usize].t = 0.4;
                self.springs[SpringId::MO as usize].t = 0.35;
                self.springs[SpringId::Ey as usize].t = -10.0;
                self.springs[SpringId::Pitch as usize].t = 0.05;
                self.kick(SpringId::Hy, -90.0);
                self.later(0.42, TimerAction::SleepYawnPeak, false);
                self.later(1.75, TimerAction::SleepYawnClose, false);
            }
            TimerAction::SleepYawnPeak => {
                if self.sleep_stage == 1 {
                    self.springs[SpringId::MO as usize].t = 1.0;
                    self.springs[SpringId::Up as usize].t = 0.94;
                    self.springs[SpringId::W as usize].t = 112.0;
                    self.squeeze = true;
                    self.osc(SpringId::Rot, 4.0, 1.0, 1.4);
                }
            }
            TimerAction::SleepYawnClose => {
                if self.sleep_stage == 1 {
                    self.squeeze = false;
                    self.springs[SpringId::MO as usize].t = 0.08;
                    self.springs[SpringId::Up as usize].t = 0.6;
                    self.springs[SpringId::W as usize].t = 102.0;
                    self.springs[SpringId::H as usize].t = 104.0;
                    self.springs[SpringId::Ey as usize].t = 0.0;
                    self.springs[SpringId::Pitch as usize].t = 0.0;
                    self.kick(SpringId::Hy, 120.0);
                    self.start_blink(1.0, 0.6, false);
                }
            }
            TimerAction::SleepFallAsleep => {
                if self.sleep_stage == 1 {
                    self.sleep_stage = 2;
                    self.apply_mood(Mood::Asleep);
                    self.z_timer = 0.8;
                }
            }
            TimerAction::GoLookLeft => {
                self.apply_mood(Mood::Idle);
                self.look(-0.8, 0.0, 0.26);
                self.springs[SpringId::Ex as usize].t = -34.0;
            }
            TimerAction::GoLookRight => {
                self.look(0.8, 0.0, 0.26);
                self.springs[SpringId::Ex as usize].t = 34.0;
            }
            TimerAction::GoShake => {
                self.look(0.0, 0.0, 0.2);
                self.springs[SpringId::Ex as usize].t = 0.0;
                self.osc(SpringId::Hx, 16.0, 3.4, 3.0);
                self.osc(SpringId::Rot, 7.0, 3.4, 3.0);
            }
            TimerAction::DoubleBlink(speed) => {
                self.start_blink(1.0, speed, true);
            }
            TimerAction::GoHappy => {
                self.apply_mood(Mood::Happy);
                if !self.engaged {
                    self.springs[SpringId::Green as usize].t = 0.0;
                }
                self.kick(SpringId::Hy, -230.0);
            }
            TimerAction::ApplyRestMood => {
                let rest = self.rest_mood();
                self.apply_mood(rest);
            }
            TimerAction::HelloHalfOpen => {
                self.springs[SpringId::Up as usize].t = 0.35;
                self.kick(SpringId::Hy, -60.0);
            }
            TimerAction::HelloGlad => {
                self.glad();
                self.kick(SpringId::Hy, -230.0);
                self.sparkle(4);
            }
            TimerAction::Kick(id, v) => {
                self.kick(id, v);
            }
            TimerAction::Settle => {
                self.settle();
            }
            TimerAction::LaneStreak { i, d } => {
                let df = f64::from(d);
                let mut p = Particle::new(
                    ParticleKind::Streak,
                    -df * (150.0 + (i as f64) * 14.0),
                    -42.0 + (i as f64) * 26.0,
                );
                p.vx = -df * 240.0;
                p.life = 0.5;
                p.size = 1.0 + ((i % 2) as f64) * 0.5;
                p.direction = -d;
                self.spawn(p);
            }
            TimerAction::LaneSettle(d) => {
                self.springs[SpringId::Ex as usize].t = d * 14.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                self.osc(SpringId::Rot, 3.0, 2.2, 3.0);
            }
            TimerAction::Sparkle(n) => {
                self.sparkle(n);
            }
            TimerAction::BsmShake => {
                self.osc(SpringId::Hx, 12.0, 5.5, 3.5);
                self.osc(SpringId::Rot, 4.0, 5.5, 3.5);
            }
            TimerAction::BsmSettle => {
                self.springs[SpringId::Amber as usize].t = 0.0;
                self.settle();
            }
            TimerAction::LeadGoLean => {
                self.springs[SpringId::Pitch as usize].t = 0.06;
                self.springs[SpringId::Ey as usize].t = -8.0;
                self.kick(SpringId::Hy, -120.0);
            }
            TimerAction::CutinRecover => {
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.kick(SpringId::Hy, -90.0);
            }
            TimerAction::GasClearQuest => {
                self.springs[SpringId::PQuest as usize].t = 0.0;
                self.look(0.0, 0.0, 0.2);
                self.kick(SpringId::Hy, -90.0);
            }
            TimerAction::SlowSteerBow => {
                self.springs[SpringId::Pitch as usize].t = 0.07;
                self.kick(SpringId::Hy, 140.0);
            }
            TimerAction::SlowSteerUnbow => {
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.start_blink(1.0, 0.5, false);
            }
            TimerAction::SlowSteerForward => {
                self.look(0.0, 0.05, 0.4);
            }
            TimerAction::CurveWind { i, d } => {
                let df = f64::from(d);
                let mut p = Particle::new(
                    ParticleKind::Wind,
                    -df * (200.0 - (i as f64) * 8.0),
                    -40.0 + (i as f64) * 34.0,
                );
                p.vx = df * 170.0;
                p.life = 0.7;
                p.direction = d;
                self.spawn(p);
            }
            TimerAction::CurveGlad => {
                self.glad();
                self.kick(SpringId::Hy, -120.0);
            }
            TimerAction::SetTarget(id, val) => {
                self.springs[id as usize].t = val;
            }
            TimerAction::ReverseBeep => {
                let mut p = Particle::new(ParticleKind::Beep, 0.0, 104.0);
                p.life = 0.7;
                self.spawn(p);
            }
            TimerAction::ParkSigh => {
                self.apply_mood(Mood::Sigh);
                self.kick(SpringId::Hy, 80.0);
            }
            TimerAction::EndBehavior => {
                self.end_behavior();
            }
            TimerAction::WinkClose(side) => {
                self.springs[side as usize].t = 1.0;
                self.kick(SpringId::Hy, -80.0);
            }
            TimerAction::ThinkIdea => {
                self.springs[SpringId::PBulb as usize].t = 1.0;
                self.apply_mood(Mood::Idle);
                self.springs[SpringId::H as usize].t = 120.0;
                self.springs[SpringId::W as usize].t = 102.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                self.springs[SpringId::Ex as usize].t = 0.0;
                self.kick(SpringId::Hy, -150.0);
                self.look(0.1, -0.2, 0.9);
            }
            TimerAction::BlinkAndEndBehavior => {
                self.start_blink(1.0, 1.0, false);
                self.end_behavior();
            }
            TimerAction::MirrorRight => {
                self.look(1.08, -0.08, 0.5);
                self.springs[SpringId::Ex as usize].t = 22.0;
                self.start_blink(1.0, 1.3, false);
            }
            TimerAction::MirrorCenter => {
                self.look(0.0, 0.0, 0.2);
                self.springs[SpringId::Ex as usize].t = 0.0;
            }
            TimerAction::PeekReturn => {
                self.springs[SpringId::Ex as usize].t = 0.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                self.kick(SpringId::Hy, -120.0);
            }
            TimerAction::GiggleHop => {
                self.kick(SpringId::Hy, -190.0);
                self.osc(SpringId::Rot, 3.0, 5.0, 4.0);
            }
            TimerAction::HumStep { sgn, note } => {
                self.kick(SpringId::Hy, 80.0);
                self.springs[SpringId::Ex as usize].t = sgn * 12.0;
                self.springs[SpringId::Er as usize].t = sgn * 5.0;
                if note {
                    self.note();
                }
            }
            TimerAction::StretchRelease => {
                self.springs[SpringId::Ey as usize].t = 0.0;
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.kick(SpringId::Hy, 190.0);
                self.apply_mood(Mood::Contact);
            }
            TimerAction::SpawnHeart => {
                self.heart();
            }
            TimerAction::ClearEyeShape => {
                self.eye_shape = None;
            }
            TimerAction::SneezeBuild => {
                self.springs[SpringId::Up as usize].t = 0.6;
                self.springs[SpringId::Ey as usize].t = -12.0;
                self.springs[SpringId::MO as usize].t = 0.55;
                self.kick(SpringId::Hy, -50.0);
            }
            TimerAction::SneezeChoo => {
                self.squeeze = true;
                self.springs[SpringId::Up as usize].t = 0.97;
                self.springs[SpringId::MO as usize].t = 0.95;
                self.springs[SpringId::Ey as usize].t = 8.0;
                self.springs[SpringId::Pitch as usize].t = 0.1;
                self.kick(SpringId::Hy, 420.0);
                self.shake = self.shake.max(5.0);
            }
            TimerAction::SneezeRecover => {
                self.squeeze = false;
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.springs[SpringId::Ey as usize].t = 0.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                self.apply_mood(Mood::Shy);
                self.osc(SpringId::Hx, 10.0, 3.6, 3.4);
                self.osc(SpringId::Rot, 4.5, 3.6, 3.4);
            }
            TimerAction::SignReturn => {
                self.look(0.08, 0.0, 0.3);
                self.springs[SpringId::Ex as usize].t = 0.0;
                self.springs[SpringId::Ey as usize].t = 0.0;
                self.springs[SpringId::Er as usize].t = 0.0;
                self.start_blink(1.0, 1.2, false);
            }
            TimerAction::CruiseStep(sgn) => {
                self.springs[SpringId::Er as usize].t = sgn * 5.0;
                self.springs[SpringId::Ex as usize].t = sgn * 10.0;
            }
            TimerAction::DriverReturn => {
                self.look(0.05, -0.05, 0.4);
                self.springs[SpringId::Ex as usize].t = 0.0;
            }
            TimerAction::SighFinish => {
                self.springs[SpringId::Pitch as usize].t = 0.0;
                self.end_behavior();
                self.start_blink(1.0, 1.0, false);
            }
        }
    }

    fn update_behaviors(&mut self, dt: f64) {
        if self.behavior.is_some()
            || self.signal != 0
            || self.dm
            || self.sleep_stage != 0
            || self.clock < self.event_until
            || self.effort > 0.2
            || self.hold.is_some_and(|(_, _, until)| self.clock < until)
            || !matches!(self.mood, Mood::Idle | Mood::Focus)
        {
            return;
        }
        self.behavior_timer -= dt;
        if self.behavior_timer > 0.0 {
            return;
        }
        let focus = self.mood == Mood::Focus;
        self.behavior_timer = if focus {
            2.5 + self.rng.next_f64() * 3.5
        } else {
            3.5 + self.rng.next_f64() * 5.0
        };
        let bored = 1.0 - self.attn;
        let mut choices: Vec<(Behavior, f64)> = Vec::new();
        for spec in &BEHAVIORS {
            let mode_ok = match spec.mode {
                BehaviorMode::Idle => !focus,
                BehaviorMode::Focus => focus,
                BehaviorMode::Both => true,
            };
            if mode_ok
                && !self.last_behaviors.contains(&spec.behavior)
                && self.idle_for >= spec.min_idle
            {
                let boost = if matches!(
                    spec.behavior,
                    Behavior::Sigh | Behavior::Roll | Behavior::Stretch | Behavior::Hum
                ) {
                    1.0 + bored * 1.4
                } else {
                    1.0
                };
                choices.push((spec.behavior, spec.weight * boost));
            }
        }
        if choices.is_empty() {
            return;
        }
        let total: f64 = choices.iter().map(|(_, w)| *w).sum();
        let mut pick = self.rng.next_f64() * total;
        let mut chosen = choices[choices.len() - 1].0;
        for (b, w) in choices {
            pick -= w;
            if pick <= 0.0 {
                chosen = b;
                break;
            }
        }
        self.last_behaviors.insert(0, chosen);
        self.last_behaviors.truncate(3);
        self.run_behavior(chosen);
        if !matches!(
            chosen,
            Behavior::Sigh | Behavior::Roll | Behavior::Stretch | Behavior::Hum
        ) {
            self.attn = (self.attn + 0.22).min(1.0);
        }
    }

    fn blink_shape(b: Blink, t: f64) -> f64 {
        if t <= 0.0 {
            return 0.0;
        }
        let close = 0.07 / b.speed;
        let hold = (if b.depth < 1.0 { 0.01 } else { 0.03 }) / b.speed;
        let opening = 0.16 / b.speed;
        if t < close {
            return b.depth * (t / close).powi(2);
        }
        if t < close + hold {
            return b.depth;
        }
        if t < close + hold + opening {
            return b.depth * (1.0 - ease_out_cubic((t - close - hold) / opening));
        }
        -1.0
    }

    fn update_blink(&mut self, dt: f64) {
        let Some(mut b) = self.blink else {
            self.blink_l = 0.0;
            self.blink_r = 0.0;
            if self.sleep_stage == 2 || self.squeeze {
                return;
            }
            self.blink_timer -= dt * (0.6 + self.attn * 0.4);
            if self.blink_timer <= 0.0 {
                let r = self.rng.next_f64();
                if self.sleep_stage == 1 {
                    self.start_blink(1.0, 0.4, false);
                } else if matches!(self.mood, Mood::Focus | Mood::Contact) && r < 0.14 {
                    self.start_blink(1.0, 0.48, false);
                } else if r < 0.16 {
                    self.start_blink(1.0, 1.0, true);
                } else if r < 0.3 {
                    self.start_blink(0.55, 1.2, false);
                } else {
                    self.start_blink(1.0, 1.0, false);
                }
                self.blink_timer = if self.sleep_stage == 1 {
                    2.4 + self.rng.next_f64() * 2.6
                } else {
                    1.8 + self.rng.next_f64() * 4.4
                };
            }
            return;
        };
        b.t += dt;
        let left = Self::blink_shape(b, b.t);
        let right = Self::blink_shape(b, b.t - 0.012);
        self.blink_l = left.max(0.0);
        self.blink_r = right.max(0.0);
        if left < 0.0 && right < 0.0 {
            self.blink = None;
            self.blink_l = 0.0;
            self.blink_r = 0.0;
            if b.double {
                self.blink_timer = 0.08;
            }
        } else {
            self.blink = Some(b);
        }
    }

    fn update_gaze(&mut self, dt: f64) {
        self.gaze_timer -= dt;
        self.micro_timer -= dt;
        let lazy = 1.0 + (1.0 - self.attn) * 1.2;
        let mut head = 15.0;
        if let Some((hx, hy, _)) = self.hold.filter(|(_, _, until)| self.clock < *until) {
            self.target = (hx, hy);
        } else if let Some(path) = self.path {
            let k = (self.clock - path.t0) / path.dur;
            head = path.head;
            if k >= 1.0 {
                self.path = None;
                self.target = (0.0, 0.0);
                self.gaze_timer = 0.8;
                match path.done {
                    PathDone::EndBehavior => self.end_behavior(),
                    PathDone::BlinkAndEndBehavior => {
                        self.start_blink(0.6, 1.2, false);
                        self.end_behavior();
                    }
                    PathDone::Sigh => self.sigh(),
                }
            } else {
                self.target = path.sample(k);
            }
        } else if self.signal != 0 {
            self.check_timer -= dt;
            if self.check_timer <= 0.0 {
                let s = f64::from(self.signal);
                self.look(s * 1.1, -0.05, 0.45);
                self.start_blink(1.0, 1.2, false);
                self.kick(SpringId::Hx, s * 90.0);
                self.check_timer = 1.8 + self.rng.next_f64() * 1.2;
            } else if self.gaze_timer <= 0.0 {
                let s = f64::from(self.signal);
                self.target = (
                    s * (0.7 + self.rng.next_f64() * 0.14),
                    (self.rng.next_f64() - 0.5) * 0.2,
                );
                self.gaze_timer = 0.7 + self.rng.next_f64() * 0.9;
            }
        } else if self.dm {
            if self.gaze_timer <= 0.0 {
                self.dm_look = 1 - self.dm_look;
                let g = (self.rng.next_f64() + self.rng.next_f64() + self.rng.next_f64() - 1.5)
                    / 1.5;
                self.target = if self.dm_look != 0 {
                    (-0.6 + g * 0.05, 0.14)
                } else {
                    (0.06 + g * 0.05, -0.06)
                };
                if self.dm_look != 0 {
                    self.kick(SpringId::Hx, -110.0);
                    self.kick(SpringId::Hy, -50.0);
                }
                self.gaze_timer = if self.dm_look != 0 {
                    0.7 + self.rng.next_f64() * 0.45
                } else {
                    0.42 + self.rng.next_f64() * 0.3
                };
                if self.rng.next_f64() < 0.35 {
                    self.start_blink(1.0, 1.25, false);
                }
            }
        } else if self.sleep_stage == 2 {
            self.target = (0.0, 0.18);
        } else if self.gaze_timer <= 0.0 {
            let base_amp = if self.mood == Mood::Focus {
                0.28
            } else if self.sleep_stage == 1 {
                0.16
            } else {
                0.75
            };
            let amp = base_amp * (0.7 + self.attn * 0.3);
            let g1 =
                (self.rng.next_f64() + self.rng.next_f64() + self.rng.next_f64() - 1.5) / 1.5;
            let g2 =
                (self.rng.next_f64() + self.rng.next_f64() + self.rng.next_f64() - 1.5) / 1.5;
            let wide = if self.rng.next_f64() < 0.22 {
                (if self.rng.next_f64() < 0.5 { -1.0 } else { 1.0 }) * amp
            } else {
                0.0
            };
            let nx = clamp(g1 * amp * 0.6 + wide, -1.0, 1.0);
            let ny = clamp(g2 * amp * 0.4, -0.7, 0.7);
            if (nx - self.target.0).hypot(ny - self.target.1) > 0.45
                && self.rng.next_f64() < 0.42
            {
                self.start_blink(1.0, 1.1, false);
            }
            self.target = (nx, ny);
            let base_t = if self.sleep_stage == 1 { 2.4 } else { 1.0 };
            self.gaze_timer = (base_t + self.rng.next_f64() * 2.6) * lazy;
        }
        if self.micro_timer <= 0.0 {
            self.micro = (
                (self.rng.next_f64() - 0.5) * 0.045,
                (self.rng.next_f64() - 0.5) * 0.035,
            );
            self.micro_timer = 0.2 + self.rng.next_f64() * 0.6;
        }
        let drift = (
            fbm(self.clock * 0.55, 4.0) * 0.012,
            fbm(self.clock * 0.5, 5.0) * 0.01,
        );
        let steer_v = self.springs[SpringId::Steer as usize].v;
        let steer_bias = if self.signal == 0
            && !self.dm
            && self.hold.is_none()
            && self.path.is_none()
            && matches!(self.mood, Mood::Focus | Mood::Idle)
        {
            steer_v / 90.0 * 0.62
        } else {
            0.0
        };
        let tx = clamp(
            self.target.0 + self.micro.0 + drift.0 + steer_bias,
            -1.15,
            1.15,
        );
        let ty = clamp(
            self.target.1 + self.micro.1 + drift.1 + if self.sleep_stage == 1 { 0.22 } else { 0.0 },
            -1.0,
            1.0,
        );
        self.springs[SpringId::GxL as usize].t = tx;
        self.springs[SpringId::GxR as usize].t = tx;
        self.springs[SpringId::GyL as usize].t = ty;
        self.springs[SpringId::GyR as usize].t = ty;
        let steer_inertia = clamp((self.steer - steer_v) * -0.07, -8.0, 8.0);
        self.springs[SpringId::Hx as usize].t = tx * head;
        self.springs[SpringId::Rot as usize].t = tx * 3.1
            + if self.mood == Mood::Think { -4.0 } else { 0.0 }
            + if self.sleep_stage != 0 { 4.0 } else { 0.0 }
            + steer_inertia
            + if self.engaged { steer_v * 0.06 } else { 0.0 };
        self.springs[SpringId::Hy as usize].t = ty * 7.0
            + match self.sleep_stage {
                1 => 6.0,
                2 => 9.0,
                _ => 0.0,
            }
            + if self.mood == Mood::Think { -4.0 } else { 0.0 };
    }

    fn update_breath(&mut self, dt: f64) {
        let mut period = match self.sleep_stage {
            2 => 6.2,
            1 => 5.2,
            _ => 4.3,
        };
        period += fbm(self.clock * 0.1, 9.0) * 0.6;
        self.breath_phase = fract(self.breath_phase + dt / period);
        let p = self.breath_phase;
        let b = if p < 0.4 {
            ease_in_out_sine(p / 0.4)
        } else {
            1.0 - ease_in_out_sine((p - 0.4) / 0.6)
        };
        self.breath = (b - 0.5) * if self.sleep_stage == 2 { 1.8 } else { 1.0 };
    }

    fn update_particles(&mut self, dt: f64) {
        if self.sleep_stage == 2 {
            self.z_timer -= dt;
            if self.z_timer <= 0.0 {
                let mut p =
                    Particle::new(ParticleKind::Z, 150.0 + self.rng.next_f64() * 18.0, -42.0);
                p.vx = 20.0;
                p.vy = -24.0;
                p.life = 2.8;
                p.size = 13.0 + self.rng.next_f64() * 5.0;
                p.phase = self.rng.next_f64() * 6.0;
                self.spawn(p);
                self.z_timer = 1.25;
            }
        }
        let sweaty = (self.tremble > 0.5 && self.rng.next_f64() < dt * 0.7)
            || (self.effort > 0.55 && self.rng.next_f64() < dt * 1.2 * self.effort);
        if sweaty {
            self.sweat();
        }
        if self.signal != 0 {
            let prev = self.tick_phase;
            self.tick_phase += dt * 1.42;
            if self.tick_phase.floor() != prev.floor() {
                let s = f64::from(self.signal);
                for i in 0..3 {
                    let mut p = Particle::new(
                        ParticleKind::Chev,
                        s * (206.0 + (i as f64) * 16.0),
                        -8.0,
                    );
                    p.vx = s * 40.0;
                    p.life = 0.5;
                    p.delay = (i as f64) * 0.07;
                    p.direction = self.signal;
                    self.spawn(p);
                }
                self.kick(SpringId::Hy, 70.0);
            }
        } else {
            self.tick_phase = 0.0;
        }
        for p in &mut self.parts {
            p.age += dt;
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            if p.kind == ParticleKind::Spark {
                p.vy += 110.0 * dt;
                p.vx *= 0.985;
            }
        }
        self.parts.retain(|p| p.age < p.life);
    }

    pub fn update(&mut self, dt: f64, inp: &FaceInputs) {
        let dt = if dt.is_finite() {
            clamp(dt, 0.0, 0.05)
        } else {
            0.0
        };
        self.clock += dt;
        self.process_inputs(dt, inp);
        self.process_music(dt, inp);
        self.run_timers();
        if self.signal == 0 && !self.dm && self.sleep_stage == 0 && self.mood.is_idle_like() {
            self.idle_for += dt;
            self.attn = (self.attn - dt / 28.0).max(0.35);
        }
        self.shake *= (-dt * 7.0).exp();
        if self.engaged && self.sleep_stage == 0 && self.clock >= self.event_until {
            self.bump_timer -= dt;
            if self.bump_timer <= 0.0 {
                let kick = 35.0 + self.rng.next_f64() * 45.0;
                self.kick(SpringId::Hy, kick);
                self.bump_timer = 2.0 + self.rng.next_f64() * 4.0;
            }
        }
        self.update_blink(dt);
        self.update_behaviors(dt);
        self.update_gaze(dt);
        self.update_breath(dt);
        for o in &mut self.oscs {
            o.t += dt;
        }
        self.oscs.retain(|o| (-o.decay * o.t).exp() >= 0.02);
        self.update_particles(dt);

        if self.slow_steer && self.engaged && self.mood == Mood::Focus {
            self.springs[SpringId::Green as usize].t = Self::SLOW_GREEN;
        }
        self.springs[SpringId::Steer as usize].t = self.steer;
        self.springs[SpringId::PNightcap as usize].t = if self.sleep_stage == 2 { 1.0 } else { 0.0 };
        self.springs[SpringId::PPhones as usize].t =
            if self.music_on && self.sleep_stage == 0 {
                1.0
            } else {
                0.0
            };
        self.springs[SpringId::PBeacon as usize].t = if self.hazard { 1.0 } else { 0.0 };
        self.springs[SpringId::PWhistle as usize].t = if self.dm { 1.0 } else { 0.0 };
        self.springs[SpringId::Drive as usize].t = if self.engaged { 1.0 } else { 0.0 };
        self.springs[SpringId::Hands as usize].t =
            if self.engaged && !self.handed_over && self.clock >= self.hands_off_until {
                1.0
            } else {
                0.0
            };

        let steps = ((dt / (1.0 / 120.0)).ceil() as usize).max(1);
        let sub_dt = dt / (steps as f64);
        for _ in 0..steps {
            for s in &mut self.springs {
                s.step(sub_dt);
            }
        }
    }
}
