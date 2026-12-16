//! NewUi 3 robot face: music detection for beat-reactive animation
//! (`mici/onroad/robot_face_music.py`).
//!
//! Display only. Two sources:
//! - [`PhoneMusic`]: the phone's player state saved by the Navdy bridge
//!   (`{"receivedAt": ..., "feedback": {"music": {"playing": true}}}`).
//! - [`BeatTracker`]: beat detection from `micd`'s `rawAudioData` (16 kHz mono
//!   PCM16) via a 512-sample Hanning STFT onset envelope, autocorrelation tempo
//!   estimation with prior and two-beat consistency, and comb-filter phase lock.

use std::{
    f64::consts::PI,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const RATE: f64 = 16_000.0;
pub const FRAME: usize = 512;
pub const HOP: usize = 256;
pub const ENV_HZ: f64 = RATE / HOP as f64;
pub const WINDOW_S: f64 = 6.0;
pub const BASS_HZ: f64 = 150.0;
pub const TOP_HZ: f64 = 8000.0;
pub const LOW_HZ: (f64, f64) = (30.0, 400.0);
pub const FLOOR_S: f64 = 1.5;
pub const MIN_BPM: f64 = 80.0;
pub const MAX_BPM: f64 = 180.0;
pub const PRIOR_BPM: f64 = 118.0;
pub const CONFIDENT: f64 = 0.2;
pub const START: f64 = 0.3;
pub const STEADY: f64 = 0.03;
pub const HOLD: usize = 6;
pub const DB_FLOOR: f64 = -100.0;
pub const DB_RANGE: f64 = 70.0;
pub const LEAD: f64 = 0.025;
pub const CAPTURE_DELAY: f64 = 0.03;

pub const NAVDY_FEEDBACK: &str = "/dev/shm/navdy-feedback.json";
pub const PHONE_CHECK_S: f64 = 1.0;
pub const PHONE_STALE_S: f64 = 10.0;
pub const PHONE_SETTLE_S: f64 = 1.5;
pub const STEADY_PERIOD: f64 = 0.5;

const SPECTRUM_BINS: usize = FRAME / 2 + 1;
const ENV_LEN: usize = 375; // int(WINDOW_S * ENV_HZ) = int(6.0 * 62.5)

/// Whether the phone is actively playing music according to the Navdy bridge
/// feedback file. Missing, corrupt, stale or paused files safely report `false`.
#[derive(Debug)]
pub struct PhoneMusic {
    path: PathBuf,
    checked: f64,
    mtime: Option<SystemTime>,
    state: bool,
    received: f64,
    since: Option<f64>,
}

impl Default for PhoneMusic {
    fn default() -> Self {
        Self::new()
    }
}

impl PhoneMusic {
    pub fn new() -> Self {
        Self::with_path(NAVDY_FEEDBACK)
    }

    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            checked: f64::NEG_INFINITY,
            mtime: None,
            state: false,
            received: f64::NEG_INFINITY,
            since: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `now`: monotonic seconds on the same clock the bridge stamps replies with.
    pub fn playing(&mut self, now: f64) -> bool {
        if !now.is_finite() {
            self.since = None;
            return false;
        }
        if now - self.checked >= PHONE_CHECK_S {
            self.checked = now;
            self.read();
        }
        let on = self.state && (now - self.received) < PHONE_STALE_S;
        if !on {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        now - since >= PHONE_SETTLE_S
    }

    fn read(&mut self) {
        let Ok(meta) = fs::metadata(&self.path) else {
            self.mtime = None;
            self.state = false;
            return;
        };
        let Ok(mtime) = meta.modified() else {
            self.mtime = None;
            self.state = false;
            return;
        };
        if self.mtime == Some(mtime) {
            return;
        }
        self.mtime = Some(mtime);
        let Ok(bytes) = fs::read(&self.path) else {
            self.state = false;
            return;
        };
        let Ok(saved) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            self.state = false;
            return;
        };
        let Some(feedback) = saved.get("feedback").and_then(|v| v.as_object()) else {
            self.state = false;
            return;
        };
        let music = feedback.get("music").and_then(|v| v.as_object());
        self.state = music
            .and_then(|m| m.get("playing"))
            .and_then(|v| v.as_bool())
            == Some(true);
        self.received = saved
            .get("receivedAt")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .unwrap_or(f64::NEG_INFINITY);
    }
}

/// Plain 120 BPM beat clock used while the phone reports playback and the cabin
/// microphone has not locked onto a beat.
#[derive(Clone, Debug)]
pub struct SteadyBeat {
    pub period: f64,
    pub strength: f64,
    pub phase: f64,
}

impl Default for SteadyBeat {
    fn default() -> Self {
        Self::new(STEADY_PERIOD, 0.6)
    }
}

impl SteadyBeat {
    pub fn new(period: f64, strength: f64) -> Self {
        Self {
            period,
            strength,
            phase: 0.0,
        }
    }

    pub fn advance(&mut self, dt: f64) -> Vec<f64> {
        let mut beats = Vec::new();
        if !dt.is_finite() || dt <= 0.0 || !self.period.is_finite() || self.period <= 0.0 {
            return beats;
        }
        self.phase += dt / self.period;
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            beats.push(self.strength);
        }
        beats
    }
}

/// Pure-Rust in-place radix-2 Cooley-Tukey FFT tables for `FRAME` (512) samples.
#[derive(Debug)]
struct Fft512 {
    bit_rev: [usize; FRAME],
    twiddle_re: [f64; FRAME / 2],
    twiddle_im: [f64; FRAME / 2],
}

impl Fft512 {
    fn new() -> Self {
        let mut bit_rev = [0usize; FRAME];
        let bits = FRAME.trailing_zeros();
        for (i, slot) in bit_rev.iter_mut().enumerate() {
            *slot = i.reverse_bits() >> (usize::BITS - bits);
        }
        let mut twiddle_re = [0.0f64; FRAME / 2];
        let mut twiddle_im = [0.0f64; FRAME / 2];
        for k in 0..(FRAME / 2) {
            let angle = -2.0 * PI * (k as f64) / (FRAME as f64);
            twiddle_re[k] = angle.cos();
            twiddle_im[k] = angle.sin();
        }
        Self {
            bit_rev,
            twiddle_re,
            twiddle_im,
        }
    }

    fn real_magnitudes(&self, input: &[f64; FRAME], out: &mut [f64; SPECTRUM_BINS]) {
        let mut re = [0.0f64; FRAME];
        let mut im = [0.0f64; FRAME];
        for (i, &rev) in self.bit_rev.iter().enumerate() {
            re[i] = input[rev];
        }
        let mut half = 1usize;
        while half < FRAME {
            let size = half << 1;
            let step = FRAME / size;
            let mut start = 0usize;
            while start < FRAME {
                for j in 0..half {
                    let tw = j * step;
                    let wr = self.twiddle_re[tw];
                    let wi = self.twiddle_im[tw];
                    let i0 = start + j;
                    let i1 = i0 + half;
                    let tr = wr * re[i1] - wi * im[i1];
                    let ti = wr * im[i1] + wi * re[i1];
                    re[i1] = re[i0] - tr;
                    im[i1] = im[i0] - ti;
                    re[i0] += tr;
                    im[i0] += ti;
                }
                start += size;
            }
            half = size;
        }
        for k in 0..SPECTRUM_BINS {
            out[k] = re[k].hypot(im[k]);
        }
    }
}

/// Spectral-flux onset & autocorrelation beat tracker matching `BeatTracker`
/// in `robot_face_music.py`.
#[derive(Debug)]
pub struct BeatTracker {
    window: [f64; FRAME],
    fft: Fft512,
    bass_bins: Vec<usize>,
    full_bins: Vec<usize>,
    low_bins: Vec<usize>,
    floor_k: f64,
    lags: Vec<usize>,
    prior: Vec<f64>,
    in_range: Vec<bool>,

    pending: Vec<f32>,
    prev: Option<[f64; SPECTRUM_BINS]>,
    floor: Option<[f64; SPECTRUM_BINS]>,
    env: [f64; ENV_LEN],
    count: usize,
    mean: f64,
    var: f64,
    o1: f64,
    o2: f64,
    t: f64,
    last_onset: f64,
    pub period: f64,
    pub phase: f64,
    pub conf: f64,
    tempo_at: f64,
    pub strength: f64,
    pub onsets: usize,
    age: f64,
    periods: Vec<f64>,
    confs: Vec<f64>,
    pub locked: bool,
}

impl Default for BeatTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl BeatTracker {
    pub fn new() -> Self {
        let mut window = [0.0f64; FRAME];
        for (i, w) in window.iter_mut().enumerate() {
            // Matches np.hanning(FRAME).astype(np.float32)
            let val = 0.5 - 0.5 * (2.0 * PI * (i as f64) / ((FRAME - 1) as f64)).cos();
            *w = f64::from(val as f32);
        }
        let mut bass_bins = Vec::new();
        let mut full_bins = Vec::new();
        let mut low_bins = Vec::new();
        for k in 0..SPECTRUM_BINS {
            let freq = (k as f64) * RATE / (FRAME as f64);
            if freq > 0.0 && freq <= BASS_HZ {
                bass_bins.push(k);
            }
            if freq > 0.0 && freq <= TOP_HZ {
                full_bins.push(k);
            }
            if freq >= LOW_HZ.0 && freq <= LOW_HZ.1 {
                low_bins.push(k);
            }
        }
        let floor_k = 1.0 - (-1.0 / (FLOOR_S * ENV_HZ)).exp();
        let lag_min = ((ENV_HZ * 60.0 / MAX_BPM) as usize).saturating_sub(1);
        let lag_max = (ENV_HZ * 60.0 / MIN_BPM) as usize + 2;
        let lags: Vec<usize> = (lag_min..lag_max).collect();
        let mut prior = Vec::with_capacity(lags.len());
        let mut in_range = Vec::with_capacity(lags.len());
        for &lag in &lags {
            let bpm = 60.0 * ENV_HZ / (lag as f64);
            let z = (bpm / PRIOR_BPM).log2() / 0.6;
            prior.push((-0.5 * z * z).exp());
            in_range.push((MIN_BPM..=MAX_BPM).contains(&bpm));
        }

        let mut tracker = Self {
            window,
            fft: Fft512::new(),
            bass_bins,
            full_bins,
            low_bins,
            floor_k,
            lags,
            prior,
            in_range,
            pending: Vec::new(),
            prev: None,
            floor: None,
            env: [0.0; ENV_LEN],
            count: 0,
            mean: 0.0,
            var: 1e-4,
            o1: 0.0,
            o2: 0.0,
            t: 0.0,
            last_onset: -9.0,
            period: 0.54,
            phase: 0.0,
            conf: 0.0,
            tempo_at: 0.0,
            strength: 0.5,
            onsets: 0,
            age: 0.0,
            periods: Vec::new(),
            confs: Vec::new(),
            locked: false,
        };
        tracker.reset();
        tracker
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.prev = None;
        self.floor = None;
        self.env = [0.0; ENV_LEN];
        self.count = 0;
        self.mean = 0.0;
        self.var = 1e-4;
        self.o1 = 0.0;
        self.o2 = 0.0;
        self.t = 0.0;
        self.last_onset = -9.0;
        self.period = 0.54;
        self.phase = 0.0;
        self.conf = 0.0;
        self.tempo_at = 0.0;
        self.strength = 0.5;
        self.onsets = 0;
        self.age = 0.0;
        self.periods.clear();
        self.confs.clear();
        self.locked = false;
    }

    pub fn bpm(&self) -> f64 {
        60.0 / self.period
    }

    /// Feed raw little-endian PCM16 mono bytes (`rawAudioData.data`).
    pub fn feed_pcm_le_bytes(&mut self, bytes: &[u8], age: f64) {
        let samples = bytes.chunks_exact(2).map(|pair| {
            let raw = i16::from_le_bytes([pair[0], pair[1]]);
            f32::from(raw) / 32768.0
        });
        self.feed_iter(samples, age);
    }

    /// Feed signed 16-bit PCM samples.
    pub fn feed_i16(&mut self, samples: &[i16], age: f64) {
        self.feed_iter(samples.iter().map(|&s| f32::from(s) / 32768.0), age);
    }

    /// Feed normalized floating-point samples in `-1.0..=1.0`.
    pub fn feed_f32(&mut self, samples: &[f32], age: f64) {
        self.feed_iter(samples.iter().copied(), age);
    }

    fn feed_iter(&mut self, samples: impl IntoIterator<Item = f32>, age: f64) {
        self.pending.extend(samples);
        let frames = if self.pending.len() >= FRAME {
            (self.pending.len() - FRAME) / HOP + 1
        } else {
            0
        };
        let total = self.pending.len();
        let mut seg = [0.0f64; FRAME];
        for k in 0..frames {
            let start = k * HOP;
            for (dst, (&src, &w)) in seg
                .iter_mut()
                .zip(self.pending[start..start + FRAME].iter().zip(self.window.iter()))
            {
                *dst = f64::from(src) * w;
            }
            self.age = age + ((total - (start + FRAME)) as f64) / RATE;
            self.process_frame(&seg);
        }
        if frames > 0 {
            self.pending.drain(..(frames * HOP));
        }
    }

    fn process_frame(&mut self, windowed: &[f64; FRAME]) {
        let mut mag = [0.0f64; SPECTRUM_BINS];
        self.fft.real_magnitudes(windowed, &mut mag);
        let scale = 4.0 / (FRAME as f64);
        let mut level = [0.0f64; SPECTRUM_BINS];
        for (dst, &m) in level.iter_mut().zip(mag.iter()) {
            let db = 20.0 * (m * scale + 1e-9).log10();
            *dst = ((db - DB_FLOOR) / DB_RANGE).clamp(0.0, 1.0);
        }
        if self.prev.is_none() {
            self.prev = Some(level);
            self.floor = Some(level);
        }
        let prev = self.prev.as_mut().expect("initialized above");
        let floor = self.floor.as_mut().expect("initialized above");
        let mut rise = [0.0f64; SPECTRUM_BINS];
        let mut white = [0.0f64; SPECTRUM_BINS];
        for k in 0..SPECTRUM_BINS {
            rise[k] = (level[k] - prev[k]).max(0.0);
            prev[k] = level[k];
            white[k] = (level[k] - floor[k]).max(0.0);
            floor[k] += (level[k] - floor[k]) * self.floor_k;
        }
        let mean_of = |arr: &[f64; SPECTRUM_BINS], bins: &[usize]| -> f64 {
            if bins.is_empty() {
                return 0.0;
            }
            let sum: f64 = bins.iter().map(|&k| arr[k]).sum();
            sum / (bins.len() as f64)
        };
        let o = mean_of(&rise, &self.bass_bins) * 0.65
            + mean_of(&rise, &self.full_bins) * 1.4
            + mean_of(&white, &self.low_bins) * 3.0;
        self.envelope(o);
        self.t += 1.0 / ENV_HZ;
        if self.t >= self.tempo_at {
            self.tempo();
            self.tempo_at = self.t + 0.5;
        }
    }

    fn envelope(&mut self, o: f64) {
        self.env[self.count % ENV_LEN] = o;
        self.count += 1;
        self.mean += (o - self.mean) * 0.03;
        self.var += ((o - self.mean).powi(2) - self.var) * 0.03;
        let sd = self.var.max(0.0).sqrt();
        let thr = self.mean + 1.4 * sd;
        if self.o1 > thr
            && self.o1 >= o
            && self.o1 > self.o2
            && self.t - self.last_onset > 0.5 * self.period
        {
            self.last_onset = self.t;
            self.onsets += 1;
            self.strength = (self.o1 / (thr + 2.0 * sd + 1e-6)).clamp(0.2, 1.0);
            if self.conf > 0.2 && self.strength > 0.4 {
                let at = self.phase - (self.age + 1.0 / ENV_HZ) / self.period;
                let err = at - at.round_ties_even();
                if err.abs() < 0.2 {
                    self.phase -= err * 0.25;
                }
            }
        }
        self.o2 = self.o1;
        self.o1 = o;
    }

    fn recent(&self, n: usize) -> Vec<f64> {
        let mut out = Vec::with_capacity(n);
        if self.count < ENV_LEN {
            let start = self.count.saturating_sub(n);
            out.extend_from_slice(&self.env[start..self.count]);
        } else {
            let head = self.count % ENV_LEN;
            let start = (head + ENV_LEN - n) % ENV_LEN;
            for i in 0..n {
                out.push(self.env[(start + i) % ENV_LEN]);
            }
        }
        out
    }

    fn tempo(&mut self) {
        let n = self.count.min(ENV_LEN);
        if (n as f64) < 3.0 * ENV_HZ {
            return;
        }
        let mut a = self.recent(n);
        let mean = a.iter().sum::<f64>() / (n as f64);
        for v in &mut a {
            *v -= mean;
        }
        let r0: f64 = a.iter().map(|&v| v * v).sum();
        if r0 <= 1e-9 {
            self.conf *= 0.5;
            return;
        }
        let mut r = Vec::with_capacity(self.lags.len());
        let mut best_idx = 0usize;
        let mut best_score = f64::NEG_INFINITY;
        for (idx, &lag) in self.lags.iter().enumerate() {
            let dot: f64 = if lag < n {
                a[lag..].iter().zip(a[..n - lag].iter()).map(|(x, y)| x * y).sum()
            } else {
                0.0
            };
            let rv = dot / r0;
            r.push(rv);
            let score = if self.in_range[idx] {
                rv * self.prior[idx]
            } else {
                f64::NEG_INFINITY
            };
            if score > best_score {
                best_score = score;
                best_idx = idx;
            }
        }
        let best = r[best_idx];
        let shift = if best_idx > 0 && best_idx + 1 < r.len() {
            let (y0, y1, y2) = (r[best_idx - 1], r[best_idx], r[best_idx + 1]);
            let den = y0 - 2.0 * y1 + y2;
            if den != 0.0 {
                ((y0 - y2) / (2.0 * den)).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let lag_f = (self.lags[best_idx] as f64) + shift;
        let period = lag_f / ENV_HZ;
        if self.periods.len() >= HOLD {
            self.periods.remove(0);
        }
        self.periods.push(period);

        let two = (2.0 * lag_f).round_ties_even().max(0.0) as usize;
        let r2 = if two < n {
            a[two..]
                .iter()
                .zip(a[..n - two].iter())
                .map(|(x, y)| x * y)
                .sum::<f64>()
                / r0
        } else {
            0.0
        };
        let mut in_range_r: Vec<f64> = r
            .iter()
            .zip(self.in_range.iter())
            .filter_map(|(&rv, &ok)| ok.then_some(rv))
            .collect();
        let med = median(&mut in_range_r);
        let conf = ((best.min(r2) - med) * 2.5).clamp(0.0, 1.0);
        let jump = (period - self.period).abs() / self.period > 0.12 && conf > 0.35;
        self.period = if jump {
            period
        } else {
            self.period + (period - self.period) * 0.4
        };
        self.conf += (conf - self.conf) * 0.5;
        if self.confs.len() >= HOLD {
            self.confs.remove(0);
        }
        self.confs.push(self.conf);

        let steady = if self.periods.len() == HOLD {
            let min_p = self.periods.iter().copied().fold(f64::INFINITY, f64::min);
            let max_p = self.periods.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (max_p - min_p) / period < STEADY
        } else {
            false
        };
        let playing = self.t - self.last_onset <= (2.0_f64).max(4.0 * self.period);
        let min_conf = self.confs.iter().copied().fold(f64::INFINITY, f64::min);
        if !self.locked && steady && playing && min_conf > START {
            self.locked = true;
        } else if self.locked && (self.conf < CONFIDENT || !playing) {
            self.locked = false;
        }
        if self.conf > 0.2 {
            self.comb_phase();
        }
    }

    fn comb_phase(&mut self) {
        let max_n = (4.0 * ENV_HZ) as usize;
        let n = self.count.min(max_n);
        if n == 0 {
            return;
        }
        let a = self.recent(n);
        let step = self.period * ENV_HZ;
        let num_offsets = step as usize;
        let num_ks = (n as f64 / step) as usize;
        if num_offsets == 0 || num_ks == 0 {
            return;
        }
        let mut best_offset = 0usize;
        let mut best_score = f64::NEG_INFINITY;
        for offset in 0..num_offsets {
            let mut sum = 0.0;
            let mut valid = 0usize;
            for k in 0..num_ks {
                let back = (k as f64 * step).round_ties_even() as isize;
                let idx = (n as isize) - 1 - (offset as isize) - back;
                if idx >= 0 {
                    sum += a[idx as usize];
                    valid += 1;
                }
            }
            let score = sum / (valid.max(1) as f64);
            if score > best_score {
                best_score = score;
                best_offset = offset;
            }
        }
        let since = ((best_offset + 1) as f64) / ENV_HZ + self.age;
        let target = since / self.period;
        let err = (self.phase - target + 0.5).rem_euclid(1.0) - 0.5;
        self.phase -= err * 0.5;
    }

    /// Advance the beat clock by `dt` seconds and return strengths of beats
    /// triggered during this step.
    pub fn advance(&mut self, dt: f64) -> Vec<f64> {
        let mut beats = Vec::new();
        if !dt.is_finite() || dt <= 0.0 || !self.period.is_finite() || self.period <= 0.0 {
            return beats;
        }
        self.phase += dt / self.period;
        while self.phase + LEAD / self.period >= 1.0 {
            self.phase -= 1.0;
            if self.locked {
                beats.push(self.strength);
            }
        }
        beats
    }
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}
