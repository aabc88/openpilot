#[derive(Debug)]
pub struct FanController {
    last_ignition: bool,
    c3: bool,
    integral: f64,
    rate: f64,
}
impl FanController {
    pub fn new(rate: u32, device: &str) -> Self {
        Self {
            last_ignition: false,
            c3: matches!(device, "tici" | "tizi"),
            integral: 0.,
            rate: f64::from(rate),
        }
    }
    pub fn update(&mut self, temperature: f64, ignition: bool) -> i32 {
        let (low, high) = if ignition { (30., 100.) } else { (0., 30.) };
        if ignition != self.last_ignition {
            self.integral = 0.;
        }
        self.last_ignition = ignition;
        let target = if self.c3 { 75. } else { 70. };
        let feedforward = if self.c3 {
            ((temperature - 60.) * 2.5).clamp(0., 100.)
        } else {
            0.
        };
        let control = feedforward.clamp(low, high);
        self.integral = (self.integral + (temperature - target) * 0.004 / self.rate)
            .clamp(low - control, high - control);
        // Source int truncates the bounded PID output, never rounds it.
        (feedforward + self.integral).clamp(low, high) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_profiles_reset_on_both_ignition_edges() {
        // Reference samples from fan_controller.py at 2 Hz, including the
        // C4 integral ramp and the C3 feed-forward term at the same 95 C.
        for (device, expected) in [
            ("mici", [0, 30, 30, 30, 62, 0, 30]),
            ("tici", [30, 30, 87, 100, 100, 30, 30]),
            ("tizi", [30, 30, 87, 100, 100, 30, 30]),
        ] {
            let mut fan = FanController::new(2, device);
            let mut run = |temperature, ignition, samples| {
                let mut output = 0;
                for _ in 0..samples {
                    output = fan.update(temperature, ignition);
                }
                output
            };
            let actual = [
                run(95., false, 1),
                run(95., false, 600),
                run(95., true, 1),
                run(95., true, 600),
                run(95., true, 649),
                run(95., false, 1),
                run(35., true, 1),
            ];
            assert_eq!(actual, expected, "{device}");
        }
    }

    #[test]
    fn c3_and_mici_fan_curves_and_limits() {
        // C3/C3X (tici/tizi) temperature feed-forward curve onroad: 60C->30, 80C->50, 90C->75, 100C->100.
        for device in ["tici", "tizi"] {
            let mut fan = FanController::new(2, device);
            assert_eq!(fan.update(60., true), 30);
            assert_eq!(fan.update(70., true), 30);
            assert!(fan.update(80., true) >= 50);
            assert!(fan.update(90., true) >= 75);
            assert_eq!(fan.update(100., true), 100);

            // Offroad clamps to [0, 30] and drops to 0 when cold (no fan wear).
            for _ in 0..1000 {
                fan.update(100., true);
            }
            assert_eq!(fan.update(100., true), 100);
            assert!(fan.update(100., false) <= 30);
            for _ in 0..1000 {
                fan.update(10., false);
            }
            assert_eq!(fan.update(10., false), 0);

            // Fast wind-up from cold soak onroad.
            for _ in 0..1000 {
                fan.update(10., true);
            }
            for _ in 0..10 {
                fan.update(90., true);
            }
            assert!(fan.update(90., true) >= 60);
        }

        // C4 (mici) keeps pure integral profile without temperature feed-forward.
        // With k_f=0, control_no_i clamps to neg_limit=30 so integral caps at pos_limit-30=70.
        let mut mici = FanController::new(2, "mici");
        assert_eq!(mici.update(60., true), 30);
        assert_eq!(mici.update(90., true), 30);
        for _ in 0..2000 {
            mici.update(100., true);
        }
        assert_eq!(mici.update(100., true), 70);
        assert!(mici.update(100., false) <= 30);
        for _ in 0..1000 {
            mici.update(10., false);
        }
        assert_eq!(mici.update(10., false), 0);
    }
}
